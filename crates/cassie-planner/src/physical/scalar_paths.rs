use super::{BinaryOp, Expr, IndexKind, IndexMeta, LogicalPlan};
use cassie_sql::ast::{NullsOrder, OrderExpr, SortDirection};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarIndexPlanPath {
    IndexSeek,
    PrefixScan,
    RangeScan,
    /// A range on the second key with no constraint on the NOT NULL leading
    /// key, answered by one range scan for each distinct leading value.
    SuffixRangeScan,
    OrderedBoundedScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalarIndexPlanShape {
    pub path: ScalarIndexPlanPath,
    /// Number of leading scalar-index key components constrained by equality.
    /// For expression indexes this counts fields first, then expression keys.
    pub equality_prefix_len: usize,
    pub range_field_index: Option<usize>,
    pub order_columns_used: usize,
    pub order_by_row_id: bool,
    pub reverse: bool,
    pub order_satisfied: bool,
    pub null_keys: ScalarIndexNullKeys,
}

/// How rows with NULL index keys, which scalar indexes do not store, affect a
/// scalar-index read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarIndexNullKeys {
    /// No matching row can have a NULL key component.
    Excluded,
    /// The leading ORDER BY key is nullable and unconstrained. NULL keys sort
    /// after every indexed row, so the index answers the query only when it
    /// yields at least `LIMIT + OFFSET` matching rows.
    SortAfterLimit,
}

#[derive(Debug, Clone, Default)]
struct FieldConstraintShape {
    equality: bool,
    lower: bool,
    upper: bool,
}

impl FieldConstraintShape {
    fn has_range(&self) -> bool {
        self.lower || self.upper
    }
}

/// Returns the scalar-index access shape for `plan`, if the index can answer it.
///
/// Rows whose index key contains NULL are not stored in scalar indexes, so a
/// shape is only returned when every key component is proven non-null for the
/// matching rows (the filter compares it with a value, or the field is named in
/// `not_null_fields`, the canonical keys of NOT NULL or primary key columns),
/// or when the single unproven key is the leading ORDER BY key with NULLs
/// sorting last under a LIMIT, reported as `ScalarIndexNullKeys::SortAfterLimit`.
#[must_use]
pub fn scalar_index_plan_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
    not_null_fields: &BTreeSet<String>,
) -> Option<ScalarIndexPlanShape> {
    if plan.command.is_some()
        || !plan.ctes.is_empty()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
        || super::source_identity::physical_collection(&plan.source).is_none()
        || index.kind != IndexKind::Scalar
    {
        return None;
    }

    if !index.expressions.is_empty() {
        return expression_index_plan_shape(plan, index);
    }

    let access_plan = super::partial_index::access_plan(plan, index);
    let plan = access_plan.as_ref();
    let constraints = filter_constraint_shapes(plan.filter.as_ref())?;
    let fields = index
        .normalized_fields()
        .iter()
        .map(|field| cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field))
        .collect::<Vec<_>>();
    if fields.is_empty()
        || constraints
            .keys()
            .any(|field| !fields.iter().any(|candidate| candidate == field))
    {
        return None;
    }
    let null_keys = key_null_proof(plan, &fields, &constraints, not_null_fields);
    let shape = field_index_plan_shape(plan, index, &fields, &constraints);
    let null_keys = null_keys?;
    let shape = shape?;
    if null_keys == ScalarIndexNullKeys::SortAfterLimit
        && !constraints_are_represented(&fields, &constraints, &shape)
    {
        return None;
    }
    Some(ScalarIndexPlanShape { null_keys, ..shape })
}

fn field_index_plan_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
    fields: &[String],
    constraints: &BTreeMap<String, FieldConstraintShape>,
) -> Option<ScalarIndexPlanShape> {
    let equality_prefix_len = fields
        .iter()
        .take_while(|field| {
            constraints
                .get(*field)
                .is_some_and(|constraint| constraint.equality)
        })
        .count();
    let range_field_index = fields
        .get(equality_prefix_len)
        .and_then(|field| constraints.get(field))
        .and_then(|constraint| constraint.has_range().then_some(equality_prefix_len));
    let Some(order_shape) = order_shape(plan, fields, equality_prefix_len) else {
        return filtered_sort_shape(fields, constraints, equality_prefix_len, range_field_index);
    };

    if equality_prefix_len == fields.len() {
        let path = if fields.len() == 1 && !order_shape.order_by_row_id {
            ScalarIndexPlanPath::IndexSeek
        } else {
            ScalarIndexPlanPath::PrefixScan
        };
        return Some(ScalarIndexPlanShape {
            path,
            equality_prefix_len,
            range_field_index,
            order_columns_used: order_shape.order_columns_used,
            order_by_row_id: order_shape.order_by_row_id,
            reverse: order_shape.reverse,
            order_satisfied: order_shape.order_satisfied,
            null_keys: ScalarIndexNullKeys::Excluded,
        });
    }

    if let Some(range_field_index) = range_field_index {
        return Some(ScalarIndexPlanShape {
            path: ScalarIndexPlanPath::RangeScan,
            equality_prefix_len,
            range_field_index: Some(range_field_index),
            order_columns_used: order_shape.order_columns_used,
            order_by_row_id: order_shape.order_by_row_id,
            reverse: order_shape.reverse,
            order_satisfied: order_shape.order_satisfied,
            null_keys: ScalarIndexNullKeys::Excluded,
        });
    }

    if equality_prefix_len > 0
        && plan.order.is_empty()
        && constraints
            .keys()
            .all(|field| fields[..equality_prefix_len].contains(field))
    {
        return Some(ScalarIndexPlanShape {
            path: ScalarIndexPlanPath::PrefixScan,
            equality_prefix_len,
            range_field_index: None,
            order_columns_used: order_shape.order_columns_used,
            order_by_row_id: order_shape.order_by_row_id,
            reverse: order_shape.reverse,
            order_satisfied: order_shape.order_satisfied,
            null_keys: ScalarIndexNullKeys::Excluded,
        });
    }

    if let Some(shape) = suffix_range_shape(plan, fields, constraints, equality_prefix_len) {
        return Some(shape);
    }

    if order_shape.order_columns_used > 0 && plan.limit_value().is_some() {
        if !order_shape.order_satisfied
            && (equality_prefix_len > 0
                || (order_shape.order_by_row_id && super::plan_is_covered_by_index(plan, index)))
        {
            return Some(ScalarIndexPlanShape {
                path: ScalarIndexPlanPath::PrefixScan,
                equality_prefix_len,
                range_field_index: None,
                order_columns_used: order_shape.order_columns_used,
                order_by_row_id: order_shape.order_by_row_id,
                reverse: order_shape.reverse,
                order_satisfied: false,
                null_keys: ScalarIndexNullKeys::Excluded,
            });
        }

        if !order_shape.order_satisfied {
            return None;
        }

        return Some(ScalarIndexPlanShape {
            path: ScalarIndexPlanPath::OrderedBoundedScan,
            equality_prefix_len,
            range_field_index: None,
            order_columns_used: order_shape.order_columns_used,
            order_by_row_id: order_shape.order_by_row_id,
            reverse: order_shape.reverse,
            order_satisfied: true,
            null_keys: ScalarIndexNullKeys::Excluded,
        });
    }

    if plan.order.is_empty() {
        return None;
    }
    filtered_sort_shape(fields, constraints, equality_prefix_len, range_field_index)
}

/// An equality prefix that represents the whole filter, optionally followed by
/// a range, for an ORDER BY the index does not provide. The executor reads the
/// matching candidates and sorts them, instead of scanning the collection.
fn filtered_sort_shape(
    fields: &[String],
    constraints: &BTreeMap<String, FieldConstraintShape>,
    equality_prefix_len: usize,
    range_field_index: Option<usize>,
) -> Option<ScalarIndexPlanShape> {
    if equality_prefix_len == 0 {
        return None;
    }
    let path = if range_field_index.is_some() {
        ScalarIndexPlanPath::RangeScan
    } else if fields.len() == 1 {
        ScalarIndexPlanPath::IndexSeek
    } else {
        ScalarIndexPlanPath::PrefixScan
    };
    let shape = ScalarIndexPlanShape {
        path,
        equality_prefix_len,
        range_field_index,
        order_columns_used: 0,
        order_by_row_id: false,
        reverse: false,
        order_satisfied: false,
        null_keys: ScalarIndexNullKeys::Excluded,
    };
    constraints_are_represented(fields, constraints, &shape).then_some(shape)
}

/// A bounded range on the second key of a NOT NULL leading key, with the
/// filter constraining nothing else and no ordering or row window. The
/// executor enumerates the distinct leading values and scans each one's range.
fn suffix_range_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    fields: &[String],
    constraints: &BTreeMap<String, FieldConstraintShape>,
    equality_prefix_len: usize,
) -> Option<ScalarIndexPlanShape> {
    let suffix = fields.get(1)?;
    let only_suffix_range = constraints.len() == 1
        && constraints
            .get(suffix)
            .is_some_and(|constraint| constraint.has_range() && !constraint.equality);
    if equality_prefix_len != 0
        || !only_suffix_range
        || !plan.order.is_empty()
        || plan.limit_value().is_some()
        || plan.offset_value().is_some()
    {
        return None;
    }
    Some(ScalarIndexPlanShape {
        path: ScalarIndexPlanPath::SuffixRangeScan,
        equality_prefix_len: 0,
        range_field_index: Some(1),
        order_columns_used: 0,
        order_by_row_id: false,
        reverse: false,
        order_satisfied: true,
        null_keys: ScalarIndexNullKeys::Excluded,
    })
}

pub fn scalar_index_order_proof_missing_candidate<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
    not_null_fields: &BTreeSet<String>,
) -> bool {
    if plan.order.is_empty()
        || plan.limit_value().is_none()
        || index.kind != IndexKind::Scalar
        || !index.expressions.is_empty()
        || scalar_index_plan_shape(plan, index, not_null_fields).is_some()
    {
        return false;
    }

    let Some(constraints) = filter_constraint_shapes(plan.filter.as_ref()) else {
        return false;
    };
    let fields = index
        .normalized_fields()
        .iter()
        .map(|field| cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field))
        .collect::<Vec<_>>();
    if fields.is_empty()
        || constraints
            .keys()
            .any(|field| !fields.iter().any(|candidate| candidate == field))
        || plan.order.iter().any(|order| order.nulls.is_some())
        || key_null_proof(plan, &fields, &constraints, not_null_fields).is_none()
    {
        return false;
    }

    let equality_prefix_len = fields
        .iter()
        .take_while(|field| {
            constraints
                .get(*field)
                .is_some_and(|constraint| constraint.equality)
        })
        .count();
    if equality_prefix_len == 0 || equality_prefix_len >= fields.len() {
        return false;
    }

    let order_terms = plan
        .order
        .iter()
        .map(|order| match &order.expr {
            Expr::Column(column) => Some((
                column.clone(),
                matches!(order.direction, SortDirection::Desc),
            )),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    let Some(order_terms) = order_terms else {
        return false;
    };
    let effective_order = order_terms
        .into_iter()
        .filter(|(column, _)| {
            !fields[..equality_prefix_len].iter().any(|field| {
                field
                    == &cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(
                        column,
                    )
            })
        })
        .collect::<Vec<_>>();
    if effective_order.len() < 2 {
        return false;
    }

    let remaining = &fields[equality_prefix_len..];
    let matched = remaining
        .iter()
        .zip(effective_order.iter())
        .take_while(|(field, (column, _))| {
            field.as_str()
                == cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(column)
        })
        .count();
    if matched != effective_order.len() {
        return false;
    }

    let first_reverse = effective_order[0].1;
    effective_order
        .iter()
        .any(|(_, reverse)| *reverse != first_reverse)
}

fn expression_index_plan_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    index: &IndexMeta,
) -> Option<ScalarIndexPlanShape> {
    let fields = index.normalized_fields();
    let expressions = index.normalized_expressions();
    let key_count = fields.len() + expressions.len();
    if key_count == 0 {
        return None;
    }

    if fields.is_empty() && expressions.len() == 1 {
        let order_shape = single_expression_order_shape(plan, &expressions[0])?;
        // Expression keys can be NULL. Without a filter on the expression the
        // ordered scan is only complete when NULLs sort after the LIMIT fills.
        if plan.filter.is_none()
            && order_shape.order_columns_used > 0
            && plan.limit_value().is_some()
            && plan.order.first().is_some_and(nulls_sort_last)
        {
            return Some(ScalarIndexPlanShape {
                path: ScalarIndexPlanPath::OrderedBoundedScan,
                equality_prefix_len: 0,
                range_field_index: None,
                order_columns_used: order_shape.order_columns_used,
                order_by_row_id: false,
                reverse: order_shape.reverse,
                order_satisfied: order_shape.order_satisfied,
                null_keys: ScalarIndexNullKeys::SortAfterLimit,
            });
        }

        if let Some(constraint) =
            single_expression_constraint_shape(plan.filter.as_ref(), &expressions[0])
        {
            if constraint.equality {
                return Some(ScalarIndexPlanShape {
                    path: ScalarIndexPlanPath::IndexSeek,
                    equality_prefix_len: 1,
                    range_field_index: None,
                    order_columns_used: order_shape.order_columns_used,
                    order_by_row_id: false,
                    reverse: order_shape.reverse,
                    order_satisfied: order_shape.order_satisfied,
                    null_keys: ScalarIndexNullKeys::Excluded,
                });
            }
            if constraint.has_range() {
                return Some(ScalarIndexPlanShape {
                    path: ScalarIndexPlanPath::RangeScan,
                    equality_prefix_len: 0,
                    range_field_index: Some(0),
                    order_columns_used: order_shape.order_columns_used,
                    order_by_row_id: false,
                    reverse: order_shape.reverse,
                    order_satisfied: order_shape.order_satisfied,
                    null_keys: ScalarIndexNullKeys::Excluded,
                });
            }
        }
    }

    if !plan.order.is_empty() {
        return None;
    }

    let equality = exact_expression_index_equalities(plan.filter.as_ref())?;
    let required_fields = fields.iter().cloned().collect::<BTreeSet<_>>();
    let required_expressions = expressions.into_iter().collect::<BTreeSet<_>>();
    if equality.fields != required_fields || equality.expressions != required_expressions {
        return None;
    }

    Some(ScalarIndexPlanShape {
        path: if key_count == 1 {
            ScalarIndexPlanPath::IndexSeek
        } else {
            ScalarIndexPlanPath::PrefixScan
        },
        equality_prefix_len: key_count,
        range_field_index: None,
        order_columns_used: 0,
        order_by_row_id: false,
        reverse: false,
        order_satisfied: true,
        null_keys: ScalarIndexNullKeys::Excluded,
    })
}

fn single_expression_order_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    expression: &str,
) -> Option<OrderShape> {
    if plan.order.is_empty() {
        return Some(OrderShape::default());
    }

    if plan.order.len() != 1 || plan.order.iter().any(|order| order.nulls.is_some()) {
        return None;
    }

    let order = &plan.order[0];
    let candidate = serde_json::to_string(&order.expr).ok()?;
    if candidate != expression {
        return None;
    }

    Some(OrderShape {
        order_columns_used: 1,
        order_by_row_id: false,
        reverse: matches!(order.direction, SortDirection::Desc),
        order_satisfied: true,
    })
}

/// The column that `condition` compares with a constant, and whether it has to
/// equal the constant.
pub(super) fn compared_column<A: Clone + std::fmt::Debug>(
    condition: &Expr<A>,
) -> Option<(String, bool)> {
    let compared = filter_constraint_shapes(Some(condition))?;
    let (column, constraint) = compared.into_iter().next()?;
    Some((column, constraint.equality))
}

/// Whether `condition` compares a key expression of `index` with constants.
pub(super) fn compares_an_expression_of<A: Clone + std::fmt::Debug>(
    condition: &Expr<A>,
    index: &IndexMeta,
) -> bool {
    index
        .normalized_expressions()
        .iter()
        .any(|expression| single_expression_constraint_shape(Some(condition), expression).is_some())
}

fn single_expression_constraint_shape<A: Clone + std::fmt::Debug>(
    filter: Option<&Expr<A>>,
    expression: &str,
) -> Option<FieldConstraintShape> {
    let mut constraint = FieldConstraintShape::default();
    collect_single_expression_constraint_shape(filter?, expression, &mut constraint)?;
    Some(constraint)
}

fn collect_single_expression_constraint_shape<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    expression: &str,
    constraint: &mut FieldConstraintShape,
) -> Option<()> {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_single_expression_constraint_shape(left, expression, constraint)?;
            collect_single_expression_constraint_shape(right, expression, constraint)
        }
        Expr::Binary { left, op, right } => {
            let (candidate, normalized) = expression_constraint_shape(left, op, right)?;
            if candidate != expression {
                return None;
            }
            match normalized {
                BinaryOp::Eq => constraint.equality = true,
                BinaryOp::Gt | BinaryOp::Gte => constraint.lower = true,
                BinaryOp::Lt | BinaryOp::Lte => constraint.upper = true,
                _ => return None,
            }
            Some(())
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } if super::expr_has_column(expr) && !matches!(expr.as_ref(), Expr::Column(_)) => {
            if !bound_can_be_materialized(low) || !bound_can_be_materialized(high) {
                return None;
            }
            let candidate = serde_json::to_string(expr.as_ref()).ok()?;
            if candidate != expression {
                return None;
            }
            constraint.lower = true;
            constraint.upper = true;
            Some(())
        }
        _ => None,
    }
}

fn expression_constraint_shape<A: Clone + std::fmt::Debug>(
    left: &Expr<A>,
    op: &BinaryOp,
    right: &Expr<A>,
) -> Option<(String, BinaryOp)> {
    match (left, right) {
        (expr, value)
            if super::expr_has_column(expr)
                && !matches!(expr, Expr::Column(_))
                && bound_can_be_materialized(value) =>
        {
            Some((serde_json::to_string(expr).ok()?, op.clone()))
        }
        (value, expr)
            if super::expr_has_column(expr)
                && !matches!(expr, Expr::Column(_))
                && bound_can_be_materialized(value) =>
        {
            Some((serde_json::to_string(expr).ok()?, reverse_binary_op(op)?))
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
struct ExactExpressionIndexEqualities {
    fields: BTreeSet<String>,
    expressions: BTreeSet<String>,
}

fn exact_expression_index_equalities<A: Clone + std::fmt::Debug>(
    filter: Option<&Expr<A>>,
) -> Option<ExactExpressionIndexEqualities> {
    let mut equality = ExactExpressionIndexEqualities::default();
    collect_exact_expression_index_equalities(filter?, &mut equality)?;
    Some(equality)
}

fn collect_exact_expression_index_equalities<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    equality: &mut ExactExpressionIndexEqualities,
) -> Option<()> {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_exact_expression_index_equalities(left, equality)?;
            collect_exact_expression_index_equalities(right, equality)
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => collect_exact_expression_index_equality(left, right, equality),
        _ => None,
    }
}

fn collect_exact_expression_index_equality<A: Clone + std::fmt::Debug>(
    left: &Expr<A>,
    right: &Expr<A>,
    equality: &mut ExactExpressionIndexEqualities,
) -> Option<()> {
    match (left, right) {
        (Expr::Column(field), value) if bound_can_be_materialized(value) => {
            equality.fields.insert(
                cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
            );
            Some(())
        }
        (value, Expr::Column(field)) if bound_can_be_materialized(value) => {
            equality.fields.insert(
                cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
            );
            Some(())
        }
        (expr, value)
            if super::expr_has_column(expr)
                && !matches!(expr, Expr::Column(_))
                && bound_can_be_materialized(value) =>
        {
            equality
                .expressions
                .insert(serde_json::to_string(expr).ok()?);
            Some(())
        }
        (value, expr)
            if super::expr_has_column(expr)
                && !matches!(expr, Expr::Column(_))
                && bound_can_be_materialized(value) =>
        {
            equality
                .expressions
                .insert(serde_json::to_string(expr).ok()?);
            Some(())
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct OrderShape {
    order_columns_used: usize,
    order_by_row_id: bool,
    reverse: bool,
    order_satisfied: bool,
}

fn order_shape<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    fields: &[String],
    equality_prefix_len: usize,
) -> Option<OrderShape> {
    if plan.order.is_empty() {
        return Some(OrderShape::default());
    }

    if plan.order.iter().any(|order| order.nulls.is_some()) {
        return None;
    }

    let order_terms = plan
        .order
        .iter()
        .map(|order| match &order.expr {
            Expr::Column(column) => Some((
                column.clone(),
                matches!(order.direction, SortDirection::Desc),
            )),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let effective_order = order_terms
        .into_iter()
        .filter(|(column, _)| {
            !fields[..equality_prefix_len].iter().any(|field| {
                field
                    == &cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(
                        column,
                    )
            })
        })
        .collect::<Vec<_>>();

    if effective_order.is_empty() {
        return Some(OrderShape {
            order_columns_used: 0,
            order_by_row_id: false,
            reverse: false,
            order_satisfied: true,
        });
    }

    let reverse = effective_order[0].1;
    if equality_prefix_len == fields.len()
        && effective_order.len() == 1
        && super::is_row_id_column(&effective_order[0].0)
    {
        return Some(OrderShape {
            order_columns_used: 0,
            order_by_row_id: true,
            reverse,
            order_satisfied: true,
        });
    }

    let remaining = &fields[equality_prefix_len..];
    let matched = remaining
        .iter()
        .zip(effective_order.iter())
        .take_while(|(field, (column, _))| {
            field.as_str()
                == cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(column)
        })
        .count();
    if matched == 0 {
        return None;
    }
    let order_satisfied = effective_order
        .iter()
        .all(|(_, direction)| *direction == reverse);

    if matched == effective_order.len() {
        return Some(OrderShape {
            order_columns_used: matched,
            order_by_row_id: false,
            reverse,
            order_satisfied,
        });
    }

    if matched == remaining.len()
        && matched + 1 == effective_order.len()
        && super::is_row_id_column(
            &effective_order
                .last()
                .expect("order columns contain trailing row id")
                .0,
        )
    {
        return Some(OrderShape {
            order_columns_used: matched,
            order_by_row_id: true,
            reverse,
            order_satisfied,
        });
    }

    None
}

/// Proves that NULL keys cannot hide rows from a field-index scan.
///
/// Returns `Excluded` when every key field is filter-constrained or NOT NULL,
/// `SortAfterLimit` when the only unproven field is the leading ORDER BY key
/// with NULLs sorting last under a LIMIT, and `None` otherwise.
fn key_null_proof<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
    fields: &[String],
    constraints: &BTreeMap<String, FieldConstraintShape>,
    not_null_fields: &BTreeSet<String>,
) -> Option<ScalarIndexNullKeys> {
    let mut unproven = fields
        .iter()
        .filter(|field| !constraints.contains_key(*field) && !not_null_fields.contains(*field))
        .cloned();
    let Some(unproven_field) = unproven.next() else {
        return Some(ScalarIndexNullKeys::Excluded);
    };
    if unproven.next().is_some() || plan.limit_value().is_none() {
        return None;
    }
    let leading_order = plan.order.iter().find(|order| {
        !matches!(&order.expr, Expr::Column(column) if constraints
            .get(&cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(column))
            .is_some_and(|constraint| constraint.equality))
    })?;
    let leads = matches!(&leading_order.expr, Expr::Column(column)
        if cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(column) == unproven_field);
    (leads && nulls_sort_last(leading_order)).then_some(ScalarIndexNullKeys::SortAfterLimit)
}

fn nulls_sort_last<A: Clone + std::fmt::Debug>(order: &OrderExpr<A>) -> bool {
    match order.nulls {
        Some(NullsOrder::Last) => true,
        Some(NullsOrder::First) => false,
        None => matches!(order.direction, SortDirection::Asc),
    }
}

/// A limit-fill check counts index hits, so every filter constraint must be
/// applied by the index scan itself rather than by a residual filter.
fn constraints_are_represented(
    fields: &[String],
    constraints: &BTreeMap<String, FieldConstraintShape>,
    shape: &ScalarIndexPlanShape,
) -> bool {
    constraints.keys().all(|constraint| {
        fields
            .iter()
            .position(|field| field == constraint)
            .is_some_and(|position| {
                position < shape.equality_prefix_len || shape.range_field_index == Some(position)
            })
    })
}

fn filter_constraint_shapes<A: Clone + std::fmt::Debug>(
    filter: Option<&Expr<A>>,
) -> Option<BTreeMap<String, FieldConstraintShape>> {
    let mut constraints = BTreeMap::new();
    let Some(filter) = filter else {
        return Some(constraints);
    };
    collect_filter_constraint_shapes(filter, &mut constraints)?;
    Some(constraints)
}

fn collect_filter_constraint_shapes<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    constraints: &mut BTreeMap<String, FieldConstraintShape>,
) -> Option<()> {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_filter_constraint_shapes(left, constraints)?;
            collect_filter_constraint_shapes(right, constraints)
        }
        Expr::Binary { left, op, right } => {
            let (field, normalized) = field_constraint_shape(left, op, right)?;
            let entry = constraints.entry(field).or_default();
            match normalized {
                BinaryOp::Eq => entry.equality = true,
                BinaryOp::Gt | BinaryOp::Gte => entry.lower = true,
                BinaryOp::Lt | BinaryOp::Lte => entry.upper = true,
                _ => return None,
            }
            Some(())
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } => {
            let Expr::Column(field) = expr.as_ref() else {
                return None;
            };
            if !bound_can_be_materialized(low) || !bound_can_be_materialized(high) {
                return None;
            }
            let entry = constraints
                .entry(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
                )
                .or_default();
            entry.lower = true;
            entry.upper = true;
            Some(())
        }
        _ => None,
    }
}

fn field_constraint_shape<'a, A: Clone + std::fmt::Debug>(
    left: &'a Expr<A>,
    op: &BinaryOp,
    right: &'a Expr<A>,
) -> Option<(String, BinaryOp)> {
    if let Some((field, op, _)) =
        super::numeric_comparison::generated_float_literal_constraint(left, op, right)
    {
        return Some((
            cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
            op,
        ));
    }
    match (left, right) {
        (Expr::Column(field), other) if bound_can_be_materialized(other) => Some((
            cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
            op.clone(),
        )),
        (other, Expr::Column(field)) if bound_can_be_materialized(other) => Some((
            cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(field),
            reverse_binary_op(op)?,
        )),
        _ => None,
    }
}

fn reverse_binary_op(op: &BinaryOp) -> Option<BinaryOp> {
    match op {
        BinaryOp::Eq => Some(BinaryOp::Eq),
        BinaryOp::Gt => Some(BinaryOp::Lt),
        BinaryOp::Gte => Some(BinaryOp::Lte),
        BinaryOp::Lt => Some(BinaryOp::Gt),
        BinaryOp::Lte => Some(BinaryOp::Gte),
        _ => None,
    }
}

// Scalar reads materialize literal and parameter bounds, not arbitrary expressions.
// Declining other constant shapes preserves their normal SQL evaluation path.
fn bound_can_be_materialized<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::StringLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null
        | Expr::Param(_) => true,
        Expr::NumberLiteral(value) => value.is_finite(),
        _ => false,
    }
}
