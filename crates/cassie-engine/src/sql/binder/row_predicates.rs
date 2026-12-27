//! Qualify each row field independently before runtime short-circuiting.
use super::super::coalesce_results::ResultTypes;
use super::super::{BinaryOp, BindingContext, Catalog};
use crate::sql::ast::{Expr, RowComparison, RowComparisonOp, TruthValue};
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_runtime::CassieError;

/// The most fields that are compared one by one. Each one but the last nests two
/// levels.
const MAX_SEPARATED: usize = 32;

/// Binds a comparison of rows. Fields of a type that the comparison of rows does
/// not hold are compared one by one, as the operators of their type do.
pub(super) fn validate(
    expr: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Expr::RowCompare(comparison) = expr else {
        return Ok(());
    };
    if needs_operators(comparison, types) {
        *expr = by_field(comparison);
        return super::validate_expression(expr, types, catalog, context);
    }
    for field in comparison.left.iter_mut().chain(&mut comparison.right) {
        super::validate_expression(field, types, catalog, context)?;
    }
    qualify(comparison, types)
}

fn needs_operators(comparison: &RowComparison, types: &ResultTypes) -> bool {
    if comparison.left.len() != comparison.right.len() || comparison.left.len() > MAX_SEPARATED {
        return false;
    }
    let other = |expr: &Expr| {
        numeric_literals(expr).is_err()
            || known_type(expr, types).is_some_and(|kind| !primitive(&kind))
    };
    comparison.left.iter().chain(&comparison.right).any(other)
}

/// The comparison of two rows as one of their fields. Rows are equal when all
/// fields are; otherwise the first fields that differ decide.
fn by_field(comparison: &RowComparison) -> Expr {
    let pairs = comparison.left.iter().zip(&comparison.right);
    let joined = |op: &BinaryOp, parts: Vec<Expr>| {
        parts
            .into_iter()
            .reduce(|left, right| binary(left, op, right))
            .unwrap_or(Expr::BoolLiteral(true))
    };
    let compared = |op: &BinaryOp| {
        pairs
            .clone()
            .map(|(left, right)| binary(left.clone(), op, right.clone()))
            .collect::<Vec<_>>()
    };
    let (strict, last) = match comparison.op {
        RowComparisonOp::Eq => return joined(&BinaryOp::And, compared(&BinaryOp::Eq)),
        RowComparisonOp::NotEq => return joined(&BinaryOp::Or, compared(&BinaryOp::NotEq)),
        RowComparisonOp::IsNotDistinctFrom | RowComparisonOp::IsDistinctFrom => {
            let same = joined(
                &BinaryOp::And,
                pairs
                    .map(|(left, right)| not_distinct(left, right))
                    .collect(),
            );
            return if matches!(comparison.op, RowComparisonOp::IsDistinctFrom) {
                Expr::Not {
                    expr: Box::new(same),
                }
            } else {
                same
            };
        }
        RowComparisonOp::Lt => (BinaryOp::Lt, BinaryOp::Lt),
        RowComparisonOp::Lte => (BinaryOp::Lt, BinaryOp::Lte),
        RowComparisonOp::Gt => (BinaryOp::Gt, BinaryOp::Gt),
        RowComparisonOp::Gte => (BinaryOp::Gt, BinaryOp::Gte),
    };
    let mut pairs = pairs.rev();
    let Some((left, right)) = pairs.next() else {
        return Expr::BoolLiteral(true);
    };
    let end = binary(left.clone(), &last, right.clone());
    pairs.fold(end, |rest, (left, right)| {
        let equal = binary(left.clone(), &BinaryOp::Eq, right.clone());
        let decided = binary(left.clone(), &strict, right.clone());
        binary(decided, &BinaryOp::Or, binary(equal, &BinaryOp::And, rest))
    })
}

fn binary(left: Expr, op: &BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op: op.clone(),
        right: Box::new(right),
    }
}

fn not_distinct(left: &Expr, right: &Expr) -> Expr {
    let is_null = |expr: &Expr| Expr::IsNull {
        expr: Box::new(expr.clone()),
        negated: false,
    };
    let equal = Expr::TruthTest {
        expr: Box::new(binary(left.clone(), &BinaryOp::Eq, right.clone())),
        truth: TruthValue::True,
        negated: false,
    };
    let absent = binary(is_null(left), &BinaryOp::And, is_null(right));
    binary(equal, &BinaryOp::Or, absent)
}

fn qualify(comparison: &mut RowComparison, types: &ResultTypes) -> Result<(), CassieError> {
    if comparison.left.len() != comparison.right.len() {
        return Err(CassieError::InvalidQuery(
            "unequal number of entries in row expressions".into(),
        ));
    }
    if comparison.left.is_empty() && !comparison.op.null_safe() {
        return Err(CassieError::Unsupported(
            "cannot compare rows of zero length".into(),
        ));
    }
    if comparison.left.len() > 1664 {
        return Err(CassieError::ResourceLimit(
            "ROW expressions can have at most 1664 entries".into(),
        ));
    }
    for (left, right) in comparison.left.iter_mut().zip(&mut comparison.right) {
        numeric_literals(left)?;
        numeric_literals(right)?;
        resolve_operators(left, types)?;
        resolve_operators(right, types)?;
        let left_type = known_type(left, types);
        let right_type = known_type(right, types);
        let selected = left_type.as_ref().or(right_type.as_ref());
        if let Some(selected) = selected {
            if !primitive(selected) {
                return Err(CassieError::Unsupported(
                    "row comparison for this field type is not yet supported".into(),
                ));
            }
            coerce_unknown(left, selected);
            coerce_unknown(right, selected);
        }
        if let (Some(left_type), Some(right_type)) = (&left_type, &right_type) {
            if !primitive(left_type) || !primitive(right_type) {
                return Err(CassieError::Unsupported(
                    "row comparison for this field type is not yet supported".into(),
                ));
            }
            if numeric(left_type) && numeric(right_type) {
                if *left_type == DataType::Float || *right_type == DataType::Float {
                    cast(left, &DataType::Float);
                    cast(right, &DataType::Float);
                }
            } else if left_type != right_type
                && !(text(left_type) && text(right_type))
                && !(timestamp(left_type) && timestamp(right_type))
            {
                return Err(CassieError::Execution(format!(
                    "operator does not exist: {} {:?} {}",
                    left_type.type_name(),
                    comparison.op,
                    right_type.type_name()
                )));
            }
        }
    }
    Ok(())
}

fn known_type(expr: &Expr, types: &ResultTypes) -> Option<DataType> {
    if matches!(expr, Expr::StringLiteral(_) | Expr::Null) {
        return None;
    }
    types
        .expression_type(expr)
        .filter(|kind| *kind != DataType::Null)
}
fn primitive(kind: &DataType) -> bool {
    numeric(kind) || text(kind) || *kind == DataType::Boolean || timestamp(kind)
}

fn timestamp(kind: &DataType) -> bool {
    matches!(
        kind,
        DataType::Timestamp
            | DataType::Extended(ExtendedType::Timestamp { .. } | ExtendedType::TimestampTz { .. })
    )
}
fn numeric(kind: &DataType) -> bool {
    matches!(
        kind,
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
    )
}
fn text(kind: &DataType) -> bool {
    matches!(kind, DataType::Text | DataType::Varchar { .. })
}
fn coerce_unknown(expr: &mut Expr, kind: &DataType) {
    if matches!(expr, Expr::StringLiteral(_) | Expr::Null) {
        let kind = if matches!(kind, DataType::Varchar { .. }) {
            &DataType::Varchar { length: None }
        } else {
            kind
        };
        cast(expr, kind);
    }
}
fn cast(expr: &mut Expr, kind: &DataType) {
    if matches!(expr, Expr::Cast { data_type, .. } if data_type == kind) {
        return;
    }
    let original = std::mem::replace(expr, Expr::Null);
    *expr = Expr::Cast {
        expr: Box::new(original),
        data_type: kind.clone(),
        source_type: None,
        identity: crate::sql::ast::CastIdentity::Scalar,
    };
}

fn numeric_literals(expression: &Expr) -> Result<(), CassieError> {
    match expression {
        Expr::Cast {
            expr,
            data_type: DataType::Float,
            ..
        } if matches!(expr.as_ref(), Expr::NumberLiteral(_)) => Ok(()),
        Expr::NumberLiteral(_) => Err(CassieError::Unsupported(
            "NUMERIC row comparison operands are not yet supported".into(),
        )),
        _ => expression.try_visit_children(numeric_literals),
    }
}

fn resolve_operators(expression: &mut Expr, types: &ResultTypes) -> Result<(), CassieError> {
    expression.try_visit_children_mut(|child| resolve_operators(child, types))?;
    if let Expr::Binary { left, op, right } = expression {
        let left = types.expression_type(left);
        let right = types.expression_type(right);
        if !super::super::integer_operators::resolve(op, left.as_ref(), right.as_ref())?
            && left.is_some()
            && right.is_some()
        {
            let floating = (left == Some(DataType::Float) || right == Some(DataType::Float))
                && [left.as_ref(), right.as_ref()]
                    .into_iter()
                    .flatten()
                    .all(|kind| numeric(kind) || *kind == DataType::Null);
            if !floating {
                return Err(CassieError::Unsupported(
                    "row arithmetic requires resolved numeric operands".into(),
                ));
            }
        }
    }
    Ok(())
}
