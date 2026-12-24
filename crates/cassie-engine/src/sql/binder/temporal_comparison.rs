//! The type in which columns of two date or time types are equal.
use super::coalesce_results::ResultTypes;
use crate::sql::ast::{BinaryOp, CastIdentity, Expr};
use crate::types::extended::ExtendedType;
use crate::types::DataType;

/// Writes `time = interval` between two columns as `time::interval = interval`.
/// A join and a decorrelated subquery look rows up by the stored values of two
/// equal columns, and a `TIME` is not stored as the interval it equals.
pub(super) fn qualify(op: &BinaryOp, left: &mut Expr, right: &mut Expr, types: &ResultTypes) {
    if !matches!(op, BinaryOp::Eq | BinaryOp::IsNotDistinctFrom)
        || !matches!((&*left, &*right), (Expr::Column(_), Expr::Column(_)))
    {
        return;
    }
    let (Some(left_type), Some(right_type)) =
        (types.expression_type(left), types.expression_type(right))
    else {
        return;
    };
    if is_time(&left_type) && is_interval(&right_type) {
        as_interval(left, left_type);
    } else if is_interval(&left_type) && is_time(&right_type) {
        as_interval(right, right_type);
    }
}

fn is_time(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Time | DataType::Extended(ExtendedType::Time { .. })
    )
}

fn is_interval(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Extended(ExtendedType::Interval { .. })
    )
}

fn as_interval(time: &mut Expr, data_type: DataType) {
    *time = Expr::Cast {
        expr: Box::new(std::mem::replace(time, Expr::Null)),
        data_type: DataType::Extended(ExtendedType::Interval { typmod: -1 }),
        source_type: Some(data_type),
        identity: CastIdentity::Scalar,
    };
}
