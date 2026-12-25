//! Per-field analyzer, vocabulary and scoring requirements for this query level.
use super::{Expr, FunctionCall, HashSet, LogicalPlan, SelectItem};
use crate::types::Value;
use std::collections::BTreeSet;

#[derive(Default)]
pub(in crate::executor::execution) struct SearchFields {
    pub(in crate::executor::execution) scored: HashSet<String>,
    pub(in crate::executor::execution) snippets: HashSet<String>,
    pub(in crate::executor::execution) expanded: HashSet<String>,
    /// The searched columns as written, which name their relation.
    pub(in crate::executor::execution) references: BTreeSet<String>,
    /// Qualified columns named by searches in a subquery.
    pub(in crate::executor::execution) nested: BTreeSet<String>,
    pub(in crate::executor::execution) nested_statistics: bool,
    /// Whether a score or an expansion reads the statistics of a column.
    statistics: bool,
    /// Whether a search function is called at all.
    calls_search: bool,
}

impl SearchFields {
    /// SQL aliases are lowered to private row names before a correlated
    /// search is evaluated. Accept both spellings of the same relation.
    pub(in crate::executor::execution) fn qualifiers(
        source: &crate::sql::ast::QuerySource,
    ) -> HashSet<String> {
        let mut names = HashSet::new();
        super::super::subquery_runs::source_qualifiers(source, &mut names);
        let carriers = names
            .iter()
            .map(|name| cassie_binder::aliases::qualifier(name))
            .collect::<Vec<_>>();
        names.extend(carriers);
        names
    }

    pub(in crate::executor::execution) fn for_plan(plan: &LogicalPlan, params: &[Value]) -> Self {
        let mut fields = Self::default();
        for expr in plan
            .filter
            .iter()
            .chain(&plan.having)
            .chain(&plan.group_by)
            .chain(&plan.distinct_on)
            .chain(plan.order.iter().map(|order| &order.expr))
        {
            fields.expression(expr, params);
        }
        fields.items(&plan.projection, params);
        fields
    }

    /// Adds the requirements of a select or `RETURNING` list.
    pub(in crate::executor::execution) fn items(&mut self, items: &[SelectItem], params: &[Value]) {
        for item in items {
            match item {
                SelectItem::Function { function, .. } => self.function(function, params),
                SelectItem::Expr { expr, .. } => self.expression(expr, params),
                SelectItem::WindowFunction { function, .. } => {
                    for expr in function
                        .args
                        .iter()
                        .chain(function.filter.as_deref())
                        .chain(&function.partition_by)
                        .chain(function.order_by.iter().map(|order| &order.expr))
                    {
                        self.expression(expr, params);
                    }
                }
                _ => {}
            }
        }
    }

    /// The requirements of one expression, such as a join condition.
    pub(in crate::executor::execution) fn for_expression(expr: &Expr, params: &[Value]) -> Self {
        let mut fields = Self::default();
        fields.expression(expr, params);
        fields
    }

    pub(in crate::executor::execution) fn needs_corpus(&self) -> bool {
        !self.scored.is_empty() || !self.expanded.is_empty()
    }

    pub(in crate::executor::execution) fn needs_statistics(&self) -> bool {
        self.statistics || !self.expanded.is_empty()
    }

    /// Whether a search function is called, which needs the settings of its
    /// column.
    pub(in crate::executor::execution) fn uses_search(&self) -> bool {
        self.calls_search
    }

    /// Adds the requirements of one expression.
    pub(in crate::executor::execution) fn expression(&mut self, expr: &Expr, params: &[Value]) {
        if let Some(statement) = expr.subquery_statement() {
            if let crate::sql::ast::QueryStatement::Select(select) = &statement.statement {
                let mut child = Self::default();
                child.items(&select.projection, params);
                for clause in select.filter.iter().chain(&select.having) {
                    child.expression(clause, params);
                }
                let owned = Self::qualifiers(&select.source);
                self.nested_statistics |= child.needs_statistics() || child.nested_statistics;
                self.nested
                    .extend(
                        child
                            .nested
                            .into_iter()
                            .chain(child.references)
                            .filter(|name| {
                                crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|path| {
                                    path.is_qualified()
                                        && !super::super::subquery_runs::spells(
                                            &owned,
                                            &super::super::subquery_runs::written_qualifier(&path),
                                        )
                                })
                            }),
                    );
            }
        }
        if let Expr::Function(call) = expr {
            self.function(call, params);
        } else {
            let _: std::ops::ControlFlow<()> = expr.try_for_each_child(|child| {
                self.expression(child, params);
                std::ops::ControlFlow::Continue(())
            });
        }
    }

    fn function(&mut self, call: &FunctionCall, params: &[Value]) {
        let is_snippet = call.name.eq_ignore_ascii_case("snippet");
        let is_score = call.name.eq_ignore_ascii_case("search_score");
        let is_search = is_score || call.name.eq_ignore_ascii_case("search");
        self.calls_search |= is_snippet || is_search;
        if let Some(Expr::Column(field)) = call.args.first() {
            if is_snippet || is_search {
                self.references.insert(field.clone());
            }
            self.statistics |= is_score || (is_search && needs_vocabulary(call, params));
            if is_snippet {
                if needs_vocabulary(call, params) {
                    // Row lookup must distinguish identically named columns on either side of a join.
                    self.expanded.insert(field.clone());
                }
                self.snippets
                    .insert(crate::sql::ColumnIdentifierPath::reference_field_key(field));
            } else if is_search {
                self.scored
                    .insert(crate::sql::ColumnIdentifierPath::reference_field_key(field));
            }
        }
        for arg in call.expressions() {
            self.expression(arg, params);
        }
    }
}

fn text_argument<'a>(expr: &'a Expr, params: &'a [Value]) -> Option<&'a str> {
    match expr {
        Expr::StringLiteral(text) => Some(text),
        Expr::Param(index) => params.get(*index).and_then(Value::as_str),
        _ => None,
    }
}

/// Whether the query of a search function may expand prefixes or typos.
fn needs_vocabulary(call: &FunctionCall, params: &[Value]) -> bool {
    let Some(syntax) = call.args.get(2) else {
        return false;
    };
    match text_argument(syntax, params) {
        Some("query") => call
            .args
            .get(1)
            .and_then(|expr| text_argument(expr, params))
            .is_none_or(cassie_search::query::requires_vocabulary),
        Some(_) => false,
        // A row-dependent selector or query may request expansions.
        None => true,
    }
}
