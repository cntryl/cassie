//! An aggregate whose arguments read only columns of an enclosing query belongs
//! to that query. It is refused where PostgreSQL refuses it. Cassie computes it
//! only where one row of each group answers as all do, in a subquery of its own
//! that reads one row, so that it is a constant beside the rows around it.

use super::{is_bare_id, Level, Walk};
use crate::sql::ast::{
    AggregateQuantifier, Expr, FunctionCall, QuerySource, QueryStatement, SelectItem,
    SelectStatement, SubqueryExpr, SubqueryKind,
};
use crate::sql::functions::is_aggregate_function;
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;
use cassie_runtime::CassieError;

/// What a clause does with an aggregate of its query level.
#[derive(Clone)]
pub(super) enum Clause {
    /// It takes none. Holds the clause as PostgreSQL names it.
    Without(&'static str),
    /// The select list, `HAVING` or `ORDER BY`, with the columns of a plain
    /// `GROUP BY`.
    With(Vec<String>),
}

/// The innermost query level, up to its own, that the arguments of an
/// aggregate read.
pub(super) struct Reading {
    depth: usize,
    nearest: Option<usize>,
    unknown: bool,
    /// An unqualified argument that two relations of its level declare.
    ambiguous: Option<String>,
}

/// The columns that a plain `GROUP BY` of `select` lists, also by position or
/// by output name. None for grouping sets.
pub(super) fn grouping_keys(select: &SelectStatement) -> Vec<String> {
    if select.grouping_subtotal {
        return Vec::new();
    }
    let column = |item: &SelectItem| match item {
        SelectItem::Column { name, .. } => Some(name.clone()),
        _ => None,
    };
    select
        .group_by
        .iter()
        .filter_map(|key| match key {
            Expr::Column(name) => {
                let listed = select.projection.iter().find(|item| {
                    matches!(item, SelectItem::Column { alias: Some(alias), .. } if alias == name)
                });
                listed.map_or_else(|| Some(name.clone()), column)
            }
            Expr::IntegerLiteral(position) => usize::try_from(*position)
                .ok()
                .and_then(|position| position.checked_sub(1))
                .and_then(|index| select.projection.get(index))
                .and_then(column),
            _ => None,
        })
        .collect()
}

/// Whether `select` reads one row without conditions.
pub(super) fn reads_one_row(select: &SelectStatement) -> bool {
    matches!(select.source, QuerySource::SingleRow)
        && select.filter.is_none()
        && select.group_by.is_empty()
        && select.having.is_none()
        && select.set.is_none()
}

/// `(SELECT call)`: `call` computed over the outer row alone.
pub(super) fn alone(call: &FunctionCall) -> Result<Expr, CassieError> {
    let mut query = crate::sql::parser::parse_statement("SELECT NULL")
        .map_err(|error| CassieError::Planner(error.to_string()))?;
    if let QueryStatement::Select(select) = &mut query.statement {
        select.projection = vec![SelectItem::Function {
            function: call.clone(),
            alias: None,
        }];
    }
    // Two subqueries are told apart by their texts.
    query.raw_sql = format!("SELECT {call:?}");
    Ok(Expr::Subquery(Box::new(SubqueryExpr::new(
        SubqueryKind::Scalar,
        query,
    ))))
}

/// Whether the two names mean one column, as far as their qualifiers tell.
fn same_column(key: &str, name: &str) -> bool {
    let (Ok(key), Ok(name)) = (
        ColumnIdentifierPath::parse(key),
        ColumnIdentifierPath::parse(name),
    ) else {
        return false;
    };
    key.field_lookup_key() == name.field_lookup_key()
        && (!key.is_qualified()
            || !name.is_qualified()
            || key.namespace_prefix_keys().pop() == name.namespace_prefix_keys().pop())
}

/// Whether `call` gives the same answer over one row of a group as over all of
/// them: repeated values do not change it, and it reads grouping columns only.
fn answers_alike(call: &FunctionCall, keys: &[String]) -> bool {
    let name = call.name.to_ascii_lowercase();
    let ignores_repeats = call.quantifier == AggregateQuantifier::Distinct
        || matches!(
            name.strip_prefix("pg_catalog.").unwrap_or(&name),
            "max" | "min" | "avg" | "bool_and" | "bool_or" | "every" | "bit_and" | "bit_or"
        );
    ignores_repeats
        && call.expressions().all(|expr| {
            !expr.any_descendant_or_self(&mut |node| match node {
                Expr::Column(name) => !keys.iter().any(|key| same_column(key, name)),
                node => node.subquery_statement().is_some(),
            })
        })
}

/// The error for an aggregate of a clause that takes none. PostgreSQL looks up
/// its arguments, one of which may be `ambiguous`, before it places it.
fn misplaced(clause: &str, ambiguous: Option<String>) -> CassieError {
    ambiguous.map_or_else(
        || {
            cassie_runtime::DiagnosticError::new(
                "42803",
                format!("aggregate functions are not allowed in {clause}"),
            )
            .into()
        },
        CassieError::AmbiguousColumn,
    )
}

impl Walk<'_> {
    /// Walks the arguments of `call`, and refuses it where it is an aggregate of
    /// a clause that takes none, or of an enclosing query that Cassie would
    /// answer otherwise. Returns whether it is one that has to be computed
    /// [`alone`].
    pub(super) fn call(
        &mut self,
        call: &mut FunctionCall,
        local: &Level,
    ) -> Result<bool, CassieError> {
        if !is_aggregate_function(&call.name) {
            call.expressions_mut()
                .try_for_each(|expr| self.expr(expr, local))?;
            return Ok(false);
        }
        let depth = self.enclosing.len();
        self.readings.push(Reading {
            depth,
            nearest: None,
            unknown: false,
            ambiguous: None,
        });
        let walked = call
            .expressions_mut()
            .try_for_each(|expr| self.expr(expr, local));
        let reading = self.readings.pop();
        walked?;
        let Some(reading) = reading.filter(|reading| !reading.unknown) else {
            return Ok(false);
        };
        let Some(level) = reading.nearest.filter(|level| *level < depth) else {
            return match &local.clause {
                Clause::Without(clause) => Err(misplaced(clause, reading.ambiguous)),
                Clause::With(_) => Ok(false),
            };
        };
        match &self.enclosing[level].clause {
            Clause::Without(clause) => Err(misplaced(clause, reading.ambiguous)),
            Clause::With(keys) if answers_alike(call, keys) => Ok(!local.single),
            Clause::With(_) => Err(CassieError::Unsupported(
                "an aggregate of an enclosing query is supported only over its grouping columns, \
                 where repeated rows do not change it"
                    .to_owned(),
            )),
        }
    }

    /// Records for each open aggregate the level that supplies `name`.
    pub(super) fn note(&mut self, name: &str, local: &Level) {
        if self.readings.is_empty() || name == "*" {
            return;
        }
        // A column that its relation lacks is reported before the aggregate.
        let level = self
            .level_of(name, local)
            .filter(|level| !self.lacks(name, *level, local));
        let ambiguous = level.is_some_and(|level| self.is_ambiguous(name, level, local));
        for reading in &mut self.readings {
            if ambiguous && reading.ambiguous.is_none() {
                reading.ambiguous = Some(name.to_owned());
            }
            match level {
                Some(level) if level <= reading.depth => {
                    reading.nearest = reading.nearest.max(Some(level));
                }
                Some(_) => {}
                None => reading.unknown = true,
            }
        }
    }

    /// Whether `name` is qualified by relations of `level` whose columns are
    /// all known and none of which is it.
    fn lacks(&self, name: &str, level: usize, local: &Level) -> bool {
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return false;
        };
        let Some(qualifier) = path.namespace_prefix_keys().pop() else {
            return false;
        };
        let field = path.field_lookup_key();
        if path.final_name() == "*" || is_bare_id(&field) || is_row_identity_column(&field) {
            return false;
        }
        let relations = self.relations(self.enclosing.get(level).unwrap_or(local));
        let mut named = relations
            .iter()
            .filter(|relation| relation.qualifier == qualifier)
            .peekable();
        named.peek().is_some()
            && named.all(|relation| {
                !relation.columns.is_empty()
                    && !relation.columns.iter().any(|column| column.is_named(name))
            })
    }

    /// Whether `name` has no qualifier and several relations of `level` declare
    /// it. In `ON CONFLICT DO UPDATE` the target and `excluded` both do.
    fn is_ambiguous(&self, name: &str, level: usize, local: &Level) -> bool {
        let level = self.enclosing.get(level).unwrap_or(local);
        let declaring = self
            .relations(level)
            .iter()
            .filter(|relation| relation.columns.iter().any(|column| column.is_named(name)))
            .count();
        ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
            && declaring + usize::from(level.shared) > 1
    }

    /// The innermost level that supplies `name`, or `None` where the columns of
    /// a level in between are not known.
    pub(super) fn level_of(&self, name: &str, local: &Level) -> Option<usize> {
        let path = ColumnIdentifierPath::parse(name).ok()?;
        let depth = self.enclosing.len();
        let levels = (0..=depth)
            .rev()
            .map(|at| (at, self.relations(self.enclosing.get(at).unwrap_or(local))))
            .collect::<Vec<_>>();
        if path.is_qualified() {
            let qualifier = path.namespace_prefix_keys().pop()?;
            let folded = qualifier.trim_matches('"');
            let exact = levels.iter().find(|(_, relations)| {
                relations
                    .iter()
                    .any(|relation| relation.qualifier == qualifier)
            });
            let found = exact.or_else(|| {
                levels.iter().find(|(_, relations)| {
                    relations.iter().any(|relation| {
                        relation
                            .qualifier
                            .trim_matches('"')
                            .eq_ignore_ascii_case(folded)
                    })
                })
            });
            return found.map(|(at, _)| *at);
        }
        let field = path.field_lookup_key();
        for (at, relations) in &levels {
            let supplies = relations.iter().any(|relation| {
                relation.qualifier == field
                    || relation.columns.iter().any(|column| column.is_named(name))
            });
            if supplies {
                return Some(*at);
            }
            if relations.iter().any(|relation| relation.columns.is_empty()) {
                return None;
            }
        }
        // A bare `id` that nothing declares is a row identity of its own level.
        is_bare_id(name).then_some(depth)
    }
}
