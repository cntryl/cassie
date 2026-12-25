//! A derived table or `WITH` query of a subquery can pass a column of an
//! enclosing query on. Binding inside it knows such a column by name only and
//! would take its output for text, so the column is written with its type.

use super::columns::{self, named, Relation};
use super::{column, Level, Reference, Walk};
use crate::sql::ast::{
    CastIdentity, Expr, QuerySource, QueryStatement, SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_runtime::CassieError;

/// Whether `name` is one of the output names `labels`.
pub(super) fn names_label(name: &str, labels: &[String]) -> bool {
    !labels.is_empty()
        && ColumnIdentifierPath::parse(name).is_ok_and(|path| {
            !path.is_qualified()
                && labels
                    .iter()
                    .any(|label| path.matches_field_name(label.trim_matches('"')))
        })
}

impl Walk<'_> {
    /// Walks the subqueries of a `FROM` item. `preceding` holds the items that
    /// a lateral one also sees.
    pub(super) fn source(
        &mut self,
        source: &mut QuerySource,
        preceding: &mut Vec<QuerySource>,
    ) -> Result<(), CassieError> {
        match source {
            QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
            QuerySource::Aliased { source, .. } => self.source(source, preceding),
            QuerySource::Values { rows } => {
                let level = self.preceding_level(preceding);
                for expr in rows.iter_mut().flatten() {
                    self.expr(expr, &level)?;
                    if !self.enclosing.is_empty() {
                        self.carry_value_columns(expr, &level)?;
                    }
                }
                Ok(())
            }
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source, preceding)?;
                let level = self.preceding_level(preceding);
                std::iter::once(rate)
                    .chain(repeatable)
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            QuerySource::TableFunction { function, .. } => {
                // The set functions of a select list may read its aggregates.
                let level = if crate::sql::ast::SELECT_SET_FUNCTIONS == function.name {
                    self.level(preceding.clone())
                } else {
                    self.preceding_level(preceding)
                };
                function
                    .expressions_mut()
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            QuerySource::Subquery {
                select, lateral, ..
            } => {
                if *lateral {
                    let level = self.preceding_level(preceding);
                    self.enclosing.push(level);
                    let walked = self.select(select);
                    self.type_passed_on(select, &[]);
                    self.enclosing.pop();
                    walked?;
                } else {
                    self.select(select)?;
                    self.type_passed_on(select, &[]);
                }
                self.list_starred_columns(select).map(drop)
            }
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left, preceding)?;
                preceding.push(left.as_ref().clone());
                let walked = self.source(right, preceding);
                preceding.pop();
                walked?;
                let level = self.level(vec![left.as_ref().clone(), right.as_ref().clone()]);
                self.expr(on, &level.without("JOIN conditions"))
            }
        }
    }

    /// A VALUES expression reads a column from an enclosing query, with the
    /// column's own type. Its later binding has only the outer row's names.
    fn carry_value_columns(&self, expr: &mut Expr, local: &Level) -> Result<(), CassieError> {
        if let Expr::Column(name) = expr {
            let owner = self
                .level_of(name, local)
                .and_then(|depth| self.enclosing.get(depth));
            if let Some(data_type) =
                owner.and_then(|level| columns::type_of(name, &self.relations(level)))
            {
                *expr = Expr::Cast {
                    expr: Box::new(Expr::Column(std::mem::take(name))),
                    data_type,
                    source_type: None,
                    identity: CastIdentity::Carried,
                };
            }
            return Ok(());
        }
        expr.try_visit_children_mut(|child| self.carry_value_columns(child, local))
    }

    pub(super) fn whole_row(&self, name: &str, local: &Level) -> Option<Expr> {
        if self.enclosing.is_empty() || ColumnIdentifierPath::parse(name).ok()?.is_qualified() {
            return None;
        }
        let level = self
            .enclosing
            .get(self.level_of(name, local)?)
            .unwrap_or(local);
        let [source] = level.sources.as_slice() else {
            return None;
        };
        if let QuerySource::Collection(path) = source {
            if crate::sql::cte_identity::reference_name(path)
                .is_some_and(|name| self.ctes[..level.ctes].iter().any(|cte| cte.name == name))
            {
                return None;
            }
        }
        super::super::whole_row::qualified_row(source, name, self.catalog, self.context)
    }

    /// The column of an enclosing query that the bare `name` reads, where the
    /// rows around the subquery do not hold it under this name.
    ///
    /// # Errors
    /// Returns `42702` for a column that the target of `ON CONFLICT DO UPDATE`
    /// and `excluded` both have.
    pub(super) fn renamed_column(
        &mut self,
        name: &str,
        local: &Level,
    ) -> Result<Option<Reference>, CassieError> {
        let is_bare = ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified());
        let Some(depth) = is_bare.then(|| self.level_of(name, local)).flatten() else {
            return Ok(None);
        };
        // Binding looks a bare name up in the query directly around only.
        let distant = depth + 1 < self.enclosing.len();
        if distant && self.enclosing[depth].shared {
            return Err(CassieError::AmbiguousColumn(name.to_owned()));
        }
        Ok(self.owned_column(name, local, depth))
    }

    fn owned_column(&mut self, name: &str, local: &Level, depth: usize) -> Option<Reference> {
        let distant = depth + 1 < self.enclosing.len();
        let relations = self.relations(self.enclosing.get(depth)?);
        let has_name = |relation: &&Relation| {
            let mut columns = relation.columns.iter();
            columns.any(|column| column.is_named(name))
        };
        let mut owners = relations.iter().filter(has_name);
        let owner = owners.next().filter(|_| owners.next().is_none())?;
        let is_hidden = self.enclosing[depth + 1..]
            .iter()
            .chain(std::iter::once(local))
            .flat_map(|level| self.relations(level))
            .any(|relation| relation.qualifier == owner.qualifier);
        if !(owner.renamed || distant) || owner.qualifier.is_empty() || is_hidden {
            return None;
        }
        let column = owner.columns.iter().find(|column| column.is_named(name))?;
        let found = Reference {
            qualifier: owner.qualifier.clone(),
            column: column.key(),
            data_type: column.data_type.clone(),
            argument: false,
        };
        self.changed = true;
        Some(found)
    }

    /// Casts each column of an enclosing query that `select` returns, or
    /// computes an output from, to its type. `inner` holds the relations between
    /// `select` and the enclosing queries.
    pub(super) fn type_passed_on(&mut self, select: &mut SelectStatement, inner: &[Relation]) {
        // A grouped list is matched with its keys as written.
        if self.enclosing.is_empty() || !select.group_by.is_empty() || select.having.is_some() {
            return;
        }
        let mut local = inner.to_vec();
        local.extend(self.relations(&self.level(vec![select.source.clone()])));
        for item in &mut select.projection {
            match item {
                SelectItem::Column { name, alias } => {
                    let Some(data_type) = self.passed_on(name, &local) else {
                        continue;
                    };
                    let label = alias.take().or_else(|| {
                        ColumnIdentifierPath::parse(name)
                            .ok()
                            .map(|path| path.implicit_output_label())
                    });
                    let expr = column(std::mem::take(name), Some(data_type));
                    *item = SelectItem::Expr { expr, alias: label };
                }
                SelectItem::Expr { expr, .. } => self.type_columns(expr, &local),
                SelectItem::Function { function, .. } => {
                    for expr in function.expressions_mut() {
                        self.type_columns(expr, &local);
                    }
                }
                SelectItem::Wildcard | SelectItem::WindowFunction { .. } => {}
            }
        }
        if let Some(set) = &mut select.set {
            self.type_passed_on(&mut set.right, inner);
        }
    }

    /// Casts the columns of enclosing queries that `expr` reads, also in the
    /// list of a subquery of it.
    fn type_columns(&mut self, expr: &mut Expr, local: &[Relation]) {
        match expr {
            Expr::Column(name) => {
                if let Some(data_type) = self.passed_on(name, local) {
                    *expr = column(std::mem::take(name), Some(data_type));
                }
            }
            // A written cast types its column already.
            Expr::Cast { expr, .. } if matches!(**expr, Expr::Column(_)) => {}
            _ => {
                if let Some(statement) = expr.subquery_statement_mut() {
                    if let QueryStatement::Select(select) = &mut statement.statement {
                        self.type_passed_on(select, local);
                    }
                }
                let _ = expr.try_visit_children_mut::<()>(|child| {
                    self.type_columns(child, local);
                    Ok(())
                });
            }
        }
    }

    /// The type to write on `name`: that of the column of an enclosing query
    /// that it reads, where no relation of `local` can be meant.
    fn passed_on(&mut self, name: &str, local: &[Relation]) -> Option<DataType> {
        let may_be_local = if ColumnIdentifierPath::parse(name).ok()?.is_qualified() {
            !named(local, name).is_empty()
        } else {
            local.iter().any(|relation| {
                relation.columns.is_empty()
                    || relation.columns.iter().any(|column| column.is_named(name))
            })
        };
        if may_be_local {
            return None;
        }
        let found = self.enclosing.iter().rev().find_map(|level| {
            let relations = self.relations(level);
            let types = named(&relations, name)
                .into_iter()
                .flat_map(|relation| &relation.columns)
                .filter(|column| column.is_named(name))
                .map(|column| column.data_type.clone())
                .collect::<Vec<_>>();
            (!types.is_empty()).then_some(types)
        })?;
        match found.as_slice() {
            [Some(data_type)] if kept_by_a_cast(data_type) => {
                self.changed = true;
                Some(data_type.clone())
            }
            _ => None,
        }
    }
}

/// Whether a cast to this type leaves each value of a column of it as it is,
/// and an output without it would be taken for text.
fn kept_by_a_cast(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Boolean
            | DataType::Uuid
            | DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(_)
    )
}
