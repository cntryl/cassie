//! The columns a query can read from its base tables, so a scan leaves the
//! others in storage.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::Arc;

use super::plan_inspection::SearchFields;
use super::{BatchRow, Expr, LogicalPlan, QuerySource, Value};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, FunctionCall, OrderExpr, ParsedStatement, QueryStatement,
    SelectItem, SelectStatement, WindowFunctionCall,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;

#[cfg(test)]
#[path = "source_columns_tests.rs"]
mod tests;

/// The names the query mentions, whichever relation they belong to. A scan or
/// join that keeps the columns with these names keeps all that the query reads.
pub(in crate::executor::execution) struct SourceColumns {
    /// Mentioned anywhere.
    names: Arc<HashSet<String>>,
    /// Mentioned by what reads the rows of the current source.
    later: Arc<HashSet<String>>,
    /// Mentioned by the current join's condition or by what reads its rows.
    joined: Arc<HashSet<String>>,
    /// The query orders rows. Equal keys follow the text of the whole row,
    /// which a stored row's identity starts.
    ordered: bool,
}

impl SourceColumns {
    /// `None` when the query needs whole rows, or might.
    pub(super) fn of(plan: &LogicalPlan, params: &[Value]) -> Option<Self> {
        let search = SearchFields::for_plan(plan, params);
        if search.needs_corpus() || !search.snippets.is_empty() {
            return None;
        }
        let mut references = References::default();
        let read = references.plan(plan);
        let later = Arc::new(references.names.clone());
        // Some joins run from the plan itself, without a set of their own.
        let read = read.is_continue() && references.join_conditions(&plan.source).is_continue();
        let joined = Arc::new(references.names.clone());
        let read = read && references.source(&plan.source).is_continue();
        // A relation's own name reads its whole row.
        if !read || !references.relations.is_disjoint(&references.unqualified) {
            return None;
        }
        Some(Self {
            names: Arc::new(references.names),
            joined,
            later,
            ordered: references.ordered,
        })
    }

    /// The columns for one join of the current source, and for its inputs. A
    /// lateral right side also reads the rows of the left one.
    pub(super) fn for_join(&self, on: &Expr, lateral: Option<&QuerySource>) -> Self {
        let mut references = References {
            names: self.later.as_ref().clone(),
            ..References::default()
        };
        let read = references.expression(on).is_continue();
        let joined = Arc::new(references.names.clone());
        let read = read && lateral.is_none_or(|source| references.source(source).is_continue());
        if !read {
            return Self {
                names: Arc::clone(&self.names),
                later: Arc::clone(&self.names),
                joined: Arc::clone(&self.names),
                ordered: self.ordered,
            };
        }
        Self {
            names: Arc::clone(&self.names),
            later: if lateral.is_some() {
                Arc::new(references.names)
            } else {
                Arc::clone(&joined)
            },
            joined,
            ordered: self.ordered,
        }
    }

    pub(super) fn reads(&self, stored_name: &str) -> bool {
        contains(&self.names, stored_name)
    }

    /// Whether a row of the current join keeps a column.
    pub(super) fn joined_rows(&self) -> impl Fn(&str) -> bool + Send + Sync + 'static {
        let joined = Arc::clone(&self.joined);
        let ordered = self.ordered;
        move |stored_name| {
            (ordered && is_row_identity_column(stored_name)) || contains(&joined, stored_name)
        }
    }
}

fn contains(names: &HashSet<String>, stored_name: &str) -> bool {
    names.contains(stored_name)
        || names.contains(&ColumnIdentifierPath::stored_field_key(stored_name))
}

/// The columns that the expressions within a source mention.
pub(in crate::executor::execution) struct MentionedColumns {
    columns: HashSet<Mention>,
    /// The qualifiers of the relations within the source.
    relations: HashSet<String>,
}

#[derive(PartialEq, Eq, Hash)]
struct Mention {
    qualifier: Option<String>,
    /// What a row can call the column, with its qualifier.
    qualified: Vec<String>,
    /// What a row can call it otherwise, or the column that it is a field of.
    others: Vec<String>,
}

impl Mention {
    fn of(path: &ColumnIdentifierPath) -> Self {
        let mut qualified = path.row_lookup_candidates();
        let mut others = path.namespace_prefix_keys();
        others.extend(qualified.pop());
        Self {
            qualifier: path.namespace_qualifier(),
            qualified,
            others,
        }
    }
}

impl MentionedColumns {
    /// `None` when `source` might read other columns as well.
    pub(in crate::executor::execution) fn of(source: &QuerySource) -> Option<Self> {
        let mut references = References::default();
        let read = references.source(source);
        read.is_continue().then_some(Self {
            columns: references.mentions,
            relations: references.qualifiers,
        })
    }

    /// Whether one of the columns can be a column of `outer`.
    pub(in crate::executor::execution) fn belong_to(&self, outer: &BatchRow) -> bool {
        self.columns.iter().any(|column| {
            let is_within = column
                .qualifier
                .as_ref()
                .is_some_and(|qualifier| self.relations.contains(qualifier));
            has_column(outer, &column.qualified) || !is_within && has_column(outer, &column.others)
        })
    }
}

/// Whether `row` or a scope around it has a column with one of `names`.
fn has_column(row: &BatchRow, names: &[String]) -> bool {
    names.iter().any(|name| {
        row.entries().iter().any(|(entry, _)| entry == name)
            || row.aliases().iter().any(|(alias, _)| alias == name)
    }) || row
        .outer_scope()
        .is_some_and(|scope| has_column(scope, names))
}

#[derive(Default)]
struct References {
    names: HashSet<String>,
    mentions: HashSet<Mention>,
    qualifiers: HashSet<String>,
    unqualified: HashSet<String>,
    relations: HashSet<String>,
    ordered: bool,
}

/// Breaks at a reference that needs whole rows.
type Read = ControlFlow<()>;

impl References {
    /// Everything that reads the rows of the plan's source.
    fn plan(&mut self, plan: &LogicalPlan) -> Read {
        self.items(&plan.projection)?;
        self.expressions(&plan.distinct_on)?;
        self.expressions(&plan.group_by)?;
        self.expressions(plan.filter.iter().chain(&plan.having))?;
        self.expressions(plan.limit.iter().chain(&plan.offset))?;
        self.order(&plan.order)?;
        self.ctes(&plan.ctes)?;
        plan.set
            .as_ref()
            .map_or(Read::Continue(()), |set| self.select(&set.right))
    }

    fn select(&mut self, select: &SelectStatement) -> Read {
        self.items(&select.projection)?;
        self.select_input(select)
    }

    fn select_input(&mut self, select: &SelectStatement) -> Read {
        self.source(&select.source)?;
        self.expressions(&select.distinct_on)?;
        self.expressions(&select.group_by)?;
        self.expressions(select.filter.iter().chain(&select.having))?;
        self.expressions(select.limit.iter().chain(&select.offset))?;
        self.order(&select.order)?;
        self.ctes(&select.ctes)?;
        select
            .set
            .as_ref()
            .map_or(Read::Continue(()), |set| self.select(&set.right))
    }

    fn statement(&mut self, statement: &ParsedStatement) -> Read {
        match &statement.statement {
            QueryStatement::Select(select) => self.select(select),
            _ => Read::Break(()),
        }
    }

    fn ctes(&mut self, ctes: &[CommonTableExpression]) -> Read {
        for cte in ctes {
            if cte.search.is_some() || cte.cycle.is_some() {
                return Read::Break(());
            }
            match &cte.query {
                CteQuery::Simple(statement) => self.statement(statement)?,
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.statement(base)?;
                    self.statement(recursive)?;
                }
            }
        }
        Read::Continue(())
    }

    fn source(&mut self, source: &QuerySource) -> Read {
        match source {
            QuerySource::Values { rows } => {
                for row in rows {
                    self.expressions(row)?;
                }
            }
            QuerySource::Collection(name) => self.relation(name.as_ref()),
            QuerySource::Cte(name) => self.relation(name),
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source)?;
                self.expressions(std::iter::once(rate).chain(repeatable))?;
            }
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } => {
                // Column aliases rename a stored relation's columns by position.
                // The other sources build their own rows, which no scan narrows.
                let builds_rows = matches!(
                    source.as_ref(),
                    QuerySource::TableFunction { .. }
                        | QuerySource::Subquery { .. }
                        | QuerySource::Values { .. }
                );
                if !column_aliases.is_empty() && !builds_rows {
                    return Read::Break(());
                }
                self.relation(alias);
                self.source(source)?;
            }
            QuerySource::TableFunction {
                name,
                function,
                form,
                ..
            } => {
                if form.is_some() {
                    return Read::Break(());
                }
                self.relation(name);
                self.function(function)?;
            }
            QuerySource::Subquery { alias, select, .. } => {
                self.relation(alias);
                self.select(select)?;
            }
            QuerySource::Join {
                left,
                right,
                on,
                using,
                ..
            } => {
                self.source(left)?;
                self.source(right)?;
                self.expression(on)?;
                using.iter().try_for_each(|name| self.column(name))?;
            }
            QuerySource::SingleRow => {}
        }
        Read::Continue(())
    }

    fn join_conditions(&mut self, source: &QuerySource) -> Read {
        let QuerySource::Join {
            left,
            right,
            on,
            using,
            ..
        } = source
        else {
            return Read::Continue(());
        };
        self.join_conditions(left)?;
        self.join_conditions(right)?;
        self.expression(on)?;
        using.iter().try_for_each(|name| self.column(name))
    }

    fn relation(&mut self, name: &str) {
        self.qualifiers
            .extend(crate::catalog::qualifier_variants(name));
        self.qualifiers
            .insert(cassie_binder::aliases::qualifier(name));
        self.relations
            .insert(ColumnIdentifierPath::reference_field_key(name));
    }

    fn items(&mut self, items: &[SelectItem]) -> Read {
        for item in items {
            match item {
                SelectItem::Wildcard => return Read::Break(()),
                SelectItem::Column { name, .. } => self.column(name)?,
                SelectItem::Function { function, .. } => self.function(function)?,
                SelectItem::Expr { expr, .. } => self.expression(expr)?,
                SelectItem::WindowFunction { function, .. } => self.window(function)?,
            }
        }
        Read::Continue(())
    }

    fn window(&mut self, function: &WindowFunctionCall) -> Read {
        if !counts_rows(&function.name, &function.args) {
            self.expressions(&function.args)?;
        }
        self.expressions(function.filter.as_deref())?;
        self.expressions(&function.partition_by)?;
        self.order(&function.order_by)
    }

    fn function(&mut self, function: &FunctionCall) -> Read {
        let arguments = if counts_rows(&function.name, &function.args) {
            &[][..]
        } else {
            &function.args[..]
        };
        self.expressions(arguments)?;
        self.expressions(function.filter.as_deref())?;
        self.order(&function.order_by)
    }

    fn order(&mut self, order: &[OrderExpr]) -> Read {
        self.ordered |= !order.is_empty();
        self.expressions(order.iter().map(|order| &order.expr))
    }

    fn expressions<'a>(&mut self, expressions: impl IntoIterator<Item = &'a Expr>) -> Read {
        expressions
            .into_iter()
            .try_for_each(|expression| self.expression(expression))
    }

    fn expression(&mut self, expression: &Expr) -> Read {
        match expression {
            Expr::Column(name) => self.column(name),
            // Some functions take a column's name as text.
            Expr::StringLiteral(text) => {
                self.names.insert(text.clone());
                Read::Continue(())
            }
            Expr::Function(function) => self.function(function),
            // What an EXISTS query selects is never read.
            Expr::Exists(statement) => match &statement.statement {
                QueryStatement::Select(select) if select.set.is_none() => {
                    if !select.projection.iter().any(is_wildcard) {
                        self.items(&select.projection)?;
                    }
                    self.select_input(select)
                }
                _ => self.statement(statement),
            },
            Expr::Subquery(subquery) => {
                self.expressions(subquery.operands())?;
                self.statement(&subquery.query)
            }
            _ => expression.try_for_each_child(|child| self.expression(child)),
        }
    }

    /// A reference may name a field of a composite column, so every part counts.
    fn column(&mut self, name: &str) -> Read {
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return Read::Break(());
        };
        if path.final_name() == "*" {
            return Read::Break(());
        }
        self.mentions.insert(Mention::of(&path));
        if !path.is_qualified() {
            self.unqualified.insert(path.field_lookup_key());
        }
        self.names.insert(path.field_lookup_key());
        self.names.insert(path.final_name().to_owned());
        for qualifier in path.namespace_prefix_keys() {
            self.names
                .insert(ColumnIdentifierPath::reference_field_key(&qualifier));
        }
        Read::Continue(())
    }
}

fn is_wildcard(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Wildcard)
}

fn counts_rows(name: &str, arguments: &[Expr]) -> bool {
    name.eq_ignore_ascii_case("count")
        && matches!(arguments, [Expr::Column(argument)] if argument == "*")
}
