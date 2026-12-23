//! Whether the keys of an index compare with the constants of a filter exactly
//! as SQL compares the values.

use super::super::index_probe_canonicalization::probe_comparison_is_exact;
use super::{
    concrete_constraints, expression_index_constraints, BoundForm, Cassie, ConcreteConstraint,
    DataType, Expr, FieldBoundEncoding, IndexMeta, LogicalPlan, Value,
};

/// Whether an index of the column that `condition` compares can answer it.
pub(super) fn index_answers_exactly(
    cassie: &Cassie,
    collection: &str,
    condition: &Expr,
    params: &[Value],
) -> bool {
    let encoding = |form| FieldBoundEncoding {
        cassie,
        collection,
        form,
    };
    !generated_float_constraint_requires_scan(cassie, collection, condition)
        && concrete_constraints(Some(condition), params, encoding(BoundForm::IndexKey)).is_some()
        && concrete_constraints(Some(condition), params, encoding(BoundForm::Original)).is_some_and(
            |constraints| {
                constraints.iter().all(|(field, constraint)| {
                    constraint_is_exact(cassie, collection, field, constraint)
                })
            },
        )
}

fn constraint_is_exact(
    cassie: &Cassie,
    collection: &str,
    field: &str,
    constraint: &ConcreteConstraint,
) -> bool {
    let bounds = constraint.lower.iter().chain(&constraint.upper);
    constraint
        .equality
        .iter()
        .chain(bounds.map(|bound| &bound.value))
        .all(|value| probe_comparison_is_exact(cassie, collection, field, value))
}

pub(super) fn scalar_index_reads_float_zero(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    plan: &LogicalPlan,
    params: &[Value],
) -> bool {
    let encoding = FieldBoundEncoding {
        cassie,
        collection,
        form: BoundForm::Original,
    };
    concrete_constraints(plan.filter.as_ref(), params, encoding).is_some_and(|constraints| {
        index.normalized_fields().iter().any(|field| {
            let field = crate::sql::ColumnIdentifierPath::stored_field_key(field);
            cassie.catalog.field_type(collection, &field) == Some(DataType::Float)
                && constraints
                    .get(&field)
                    .is_some_and(constraint_contains_zero)
        })
    })
}

pub(super) fn scalar_index_reads_unsafe_expression_bounds(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    plan: &LogicalPlan,
    params: &[Value],
) -> bool {
    let encoding = FieldBoundEncoding {
        cassie,
        collection,
        form: BoundForm::Original,
    };
    !index.expressions.is_empty()
        && expression_index_constraints(plan.filter.as_ref(), params, encoding).is_some_and(
            |constraints| {
                index.normalized_expressions().iter().any(|expression| {
                    constraints
                        .expressions
                        .get(expression)
                        .is_some_and(constraint_contains_unsafe_expression_bound)
                })
            },
        )
}

fn constraint_contains_zero(constraint: &ConcreteConstraint) -> bool {
    constraint
        .equality
        .iter()
        .chain(constraint.lower.iter().map(|bound| &bound.value))
        .chain(constraint.upper.iter().map(|bound| &bound.value))
        .any(is_zero_number)
}

fn constraint_contains_unsafe_expression_bound(constraint: &ConcreteConstraint) -> bool {
    constraint
        .equality
        .iter()
        .chain(constraint.lower.iter().map(|bound| &bound.value))
        .chain(constraint.upper.iter().map(|bound| &bound.value))
        .any(|value| {
            value.is_number()
                || value
                    .as_str()
                    .is_some_and(crate::types::temporal::is_canonical_timestamp_text)
        })
}

pub(super) fn is_zero_number(value: &serde_json::Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.is_finite() && number == 0.0)
}

pub(super) fn scalar_index_requires_semantic_scan(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    plan: &LogicalPlan,
    params: &[Value],
) -> bool {
    if plan
        .filter
        .as_ref()
        .is_some_and(|filter| generated_float_constraint_requires_scan(cassie, collection, filter))
    {
        return true;
    }
    let fields = index.normalized_fields();
    let encoding = FieldBoundEncoding {
        cassie,
        collection,
        form: BoundForm::Original,
    };
    concrete_constraints(plan.filter.as_ref(), params, encoding).is_some_and(|constraints| {
        fields.iter().any(|field| {
            constraints
                .get(&crate::sql::ColumnIdentifierPath::stored_field_key(field))
                .is_some_and(|constraint| {
                    !constraint_is_exact(cassie, collection, field, constraint)
                })
        })
    })
}

fn generated_float_constraint_requires_scan(
    cassie: &Cassie,
    collection: &str,
    expr: &Expr,
) -> bool {
    if let Expr::Binary { left, op, right } = expr {
        if let Some((field, _, _)) =
            crate::sql::numeric_comparison::generated_float_literal_constraint(left, op, right)
        {
            if cassie.catalog.field_type(
                collection,
                &crate::sql::ColumnIdentifierPath::reference_field_key(field),
            ) != Some(DataType::Float)
            {
                return true;
            }
        }
    }
    expr.any_child(|child| generated_float_constraint_requires_scan(cassie, collection, child))
}
