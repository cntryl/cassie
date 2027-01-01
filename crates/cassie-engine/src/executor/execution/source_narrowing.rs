//! Lets the query around a view, a derived table or a `WITH` query limit what
//! that body reads. The query still applies its own `WHERE` and `LIMIT`, so a
//! condition that is not passed on only costs time.

use std::collections::HashSet;

use super::super::subquery_runs::{source_qualifiers, spells, written_qualifier};
use super::super::volatile_plan_inspection::evaluates_volatile;
use super::source_rows::source_row_budget;
use super::SourceExecutionEnv;
use super::{plan_inspection, plan_uses_aggregate, LogicalPlan, PlanExecutionEnv, QuerySource};
use crate::catalog::Catalog;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::{BinaryOp, CommonTableExpression, CteMaterialization, Expr, SelectItem};
use crate::sql::ColumnIdentifierPath;
use crate::types::{DataType, ObjectIdKind};

/// What the query around a body needs of its rows.
#[derive(Clone, Copy)]
pub(super) struct Narrowing<'a> {
    filter: &'a Expr,
    /// The source that the names of `filter` belong to.
    source: &'a QuerySource,
}

impl<'a> Narrowing<'a> {
    /// The conditions of `plan` on its source, when that is a single relation.
    pub(super) fn of(plan: &'a LogicalPlan) -> Option<Self> {
        let filter = plan.filter.as_ref()?;
        body_source(&plan.source).then_some(Self {
            filter,
            source: &plan.source,
        })
    }

    /// Only the first condition may restrict catalog reads. Evaluating a later
    /// term first could hide a failure in an earlier expression. The normal
    /// filter still checks every returned row.
    fn attribute_oid(self, env: &SourceExecutionEnv<'_>) -> Option<i64> {
        let mut term = self.filter;
        while let Expr::Binary {
            left,
            op: BinaryOp::And,
            ..
        } = term
        {
            term = left;
        }
        let Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = term
        else {
            return None;
        };
        let ((Expr::Column(name), value) | (value, Expr::Column(name))) =
            (left.as_ref(), right.as_ref())
        else {
            return None;
        };
        let mut qualifiers = HashSet::new();
        source_qualifiers(self.source, &mut qualifiers);
        // The binder uses the numeric companion for a regclass comparison.
        position_of(
            name,
            &["attrelid".to_owned(), "attrelid_oid".to_owned()],
            &qualifiers,
        )?;
        match value {
            Expr::IntegerLiteral(oid) => Some(*oid),
            Expr::Cast {
                expr,
                data_type: DataType::ObjectId(ObjectIdKind::RegClass),
                ..
            } if matches!(expr.as_ref(), Expr::StringLiteral(_) | Expr::Param(_)) => {
                let scalar = crate::executor::filter::eval_scalar(
                    &super::BatchRow::new(Vec::new()),
                    value,
                    env.params,
                    None,
                    env.user_functions,
                    None,
                    env.session,
                )
                .ok()?;
                match scalar {
                    crate::executor::filter::ScalarValue::Int(oid) => Some(oid),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Adds the conditions to `body`, whose columns the query knows as `names`.
    fn apply(self, body: &mut LogicalPlan, names: &[String], catalog: &Catalog) {
        if !takes_conditions(body) {
            return;
        }
        let Some(columns) = body_columns(body, catalog) else {
            return;
        };
        if columns.len() != names.len() {
            return;
        }
        let mut qualifiers = HashSet::new();
        source_qualifiers(self.source, &mut qualifiers);
        let mut terms = Vec::new();
        conjuncts(self.filter, &mut terms);
        let passed = terms
            .into_iter()
            .filter_map(|term| {
                translated(term, &|name| {
                    let position = position_of(name, names, &qualifiers)?;
                    columns[position].clone().map(Expr::Column)
                })
            })
            .collect::<Vec<_>>();
        if passed.is_empty() || evaluates_volatile(body, catalog) {
            return;
        }
        // The conditions of the body come first, as they do without the others.
        body.filter = body
            .filter
            .take()
            .into_iter()
            .chain(passed)
            .reduce(|left, right| Expr::Binary {
                left: Box::new(left),
                op: BinaryOp::And,
                right: Box::new(right),
            });
    }
}

pub(super) fn virtual_rows(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    narrowing: Option<Narrowing<'_>>,
) -> Option<Result<Vec<super::virtual_views::VirtualRow>, cassie_runtime::CassieError>> {
    let attribute_oid = narrowing
        .filter(|_| name == "pg_catalog.pg_attribute")
        .and_then(|need| need.attribute_oid(env));
    let rows = super::virtual_views::rows_with_default_database(
        &env.cassie.catalog,
        &env.cassie.midge,
        name,
        env.session,
        &env.cassie.default_database,
        attribute_oid,
    )?;
    Some(rows.map(|mut rows| {
        if let Some(oid) = crate::catalog::virtual_tableoid::oid(name) {
            for row in &mut rows {
                row.push(cassie_catalog::virtual_views::row::oid_value(
                    crate::catalog::virtual_tableoid::NAME,
                    i64::from(oid),
                ));
            }
        }
        rows
    }))
}

/// Applies what the query around `body` needs to it. `limit` is the number of
/// rows after which that query stops.
pub(super) fn narrow(
    body: &mut LogicalPlan,
    names: impl FnOnce() -> Vec<String>,
    (needs, limit): (Option<Narrowing<'_>>, Option<usize>),
    catalog: &Catalog,
) {
    if let Some(needs) = needs {
        needs.apply(body, &names(), catalog);
    }
    if let Some(limit) = limit.and_then(|limit| i64::try_from(limit).ok()) {
        if body.command.is_none() && body.limit.is_none() && body.offset.is_none() {
            body.limit = Some(Expr::IntegerLiteral(limit));
        }
    }
}

/// As [`narrow`], for a body whose rows keep the names of its select list.
pub(super) fn narrow_subquery(
    body: &mut LogicalPlan,
    needs: (Option<Narrowing<'_>>, Option<usize>),
    catalog: &Catalog,
) {
    let names = output_names(body, catalog);
    narrow(body, || names, needs, catalog);
}

/// Applies what `plan` needs of its last definition `cte` to its `body`, when
/// the source of `plan` is the only place that reads it.
pub(in crate::executor::execution) fn narrow_cte(
    body: &mut LogicalPlan,
    plan: &LogicalPlan,
    cte: &CommonTableExpression,
    env: &PlanExecutionEnv<'_>,
) {
    let catalog = &env.cassie.catalog;
    let is_last = plan.ctes.last().is_some_and(|last| std::ptr::eq(last, cte));
    if !is_last
        || cte.materialization == CteMaterialization::Materialized
        || cte.search.is_some()
        || cte.cycle.is_some()
        || plan.set.is_some()
        || !reads(&plan.source, &cte.name)
        || has_subquery(plan)
        || plan_inspection::SearchFields::for_plan(plan, env.params).needs_corpus()
    {
        return;
    }
    let names = if cte.aliases.is_empty() {
        output_names(body, catalog)
    } else {
        cte.aliases.clone()
    };
    let limit = plan.limit.is_some().then(|| {
        let reader = LogicalPlan {
            ctes: Vec::new(),
            ..plan.clone()
        };
        source_row_budget(&reader, env.controls.max_result_rows)
    });
    let limit = limit.flatten();
    narrow(body, || names, (Narrowing::of(plan), limit), catalog);
}

/// The names that the rows of a derived table have. Empty when they are not
/// certain, so that no condition is passed on.
fn output_names(body: &LogicalPlan, catalog: &Catalog) -> Vec<String> {
    match body.projection.as_slice() {
        [SelectItem::Wildcard] => stored_columns(&body.source, catalog).unwrap_or_default(),
        items => items.iter().map(SelectItem::output_name).collect(),
    }
}

fn body_source(source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } => column_aliases.is_empty() && body_source(source),
        QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::Subquery { .. } => true,
        _ => false,
    }
}

fn reads(source: &QuerySource, cte: &str) -> bool {
    match source {
        QuerySource::Cte(name) => name == cte,
        QuerySource::Aliased { source, .. } => reads(source, cte),
        _ => false,
    }
}

fn has_subquery(plan: &LogicalPlan) -> bool {
    let mut contains =
        |expr: &Expr| expr.any_descendant_or_self(&mut |node| node.subquery_statement().is_some());
    plan.projection.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => contains(expr),
        SelectItem::Function { function, .. } => function.expressions().any(&mut contains),
        SelectItem::WindowFunction { function, .. } => {
            crate::sql::functions::window_inputs(function).any(&mut contains)
        }
        SelectItem::Column { .. } | SelectItem::Wildcard => false,
    }) || plan
        .filter
        .iter()
        .chain(&plan.having)
        .chain(&plan.group_by)
        .chain(&plan.distinct_on)
        .chain(plan.order.iter().map(|order| &order.expr))
        .any(contains)
}

/// Whether a condition on the columns of `body` can be applied to each row
/// before the other clauses, without a change of the rows that it returns.
fn takes_conditions(body: &LogicalPlan) -> bool {
    body.command.is_none()
        && body.set.is_none()
        && body.limit.is_none()
        && body.offset.is_none()
        && body.distinct_on.is_empty()
        && body.group_by.is_empty()
        && body.having.is_none()
        && !plan_uses_aggregate(body)
        && !body
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
}

/// The columns that `body` returns unchanged, by their names inside of it.
fn body_columns(body: &LogicalPlan, catalog: &Catalog) -> Option<Vec<Option<String>>> {
    match body.projection.as_slice() {
        [SelectItem::Wildcard] => Some(
            stored_columns(&body.source, catalog)?
                .iter()
                .map(|name| Some(ColumnIdentifierPath::from_field_name(name).canonical_sql()))
                .collect(),
        ),
        items => items
            .iter()
            .map(|item| match item {
                SelectItem::Wildcard => None,
                SelectItem::Column { name, .. } => Some(Some(name.clone())),
                _ => Some(None),
            })
            .collect(),
    }
}

/// The columns that `*` stands for when `source` is one stored relation.
fn stored_columns(source: &QuerySource, catalog: &Catalog) -> Option<Vec<String>> {
    let name = match source {
        QuerySource::Collection(name) => name,
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } if column_aliases.is_empty() => match source.as_ref() {
            QuerySource::Collection(name) => name,
            _ => return None,
        },
        _ => return None,
    };
    let schema = catalog.get_schema(name)?;
    let names = schema.fields.iter().map(|field| field.name.clone());
    // A table without an `id` of its own shows its row identity in `*`.
    let names = names.collect::<Vec<_>>();
    names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("id"))
        .then_some(names)
}

fn position_of(name: &str, names: &[String], qualifiers: &HashSet<String>) -> Option<usize> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    if path.is_qualified() && !spells(qualifiers, &written_qualifier(&path)) {
        return None;
    }
    let key = path.field_lookup_key();
    names
        .iter()
        .position(|name| ColumnIdentifierPath::stored_field_key(name) == key)
}

/// `term` with the columns that `column` gives, when it only compares columns
/// and constants. Such a term cannot fail for a row that the query rules out.
fn translated(term: &Expr, column: &impl Fn(&str) -> Option<Expr>) -> Option<Expr> {
    match term {
        Expr::Column(name) => column(name),
        Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => Some(term.clone()),
        Expr::Cast { expr, .. } if is_literal(expr) => Some(term.clone()),
        Expr::Binary { op, .. } if !compares(op) => None,
        Expr::Binary { .. }
        | Expr::Not { .. }
        | Expr::IsNull { .. }
        | Expr::TruthTest { .. }
        | Expr::InList { .. }
        | Expr::Between { .. } => {
            let mut complete = true;
            let translated = term.map_children(|child| {
                self::translated(child, column).unwrap_or_else(|| {
                    complete = false;
                    Expr::Null
                })
            });
            complete.then_some(translated)
        }
        _ => None,
    }
}

/// Whether `term` only compares columns and constants. It gives the same answer
/// for a row wherever it is checked, and fails only for a malformed constant.
pub(super) fn is_plain_comparison(term: &Expr) -> bool {
    translated(term, &|name| Some(Expr::Column(name.to_owned()))).is_some()
}

fn is_literal(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::StringLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::IntegerLiteral(_)
            | Expr::NumericLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::Null
    )
}

fn compares(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::And
            | BinaryOp::Or
            | BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
    )
}
