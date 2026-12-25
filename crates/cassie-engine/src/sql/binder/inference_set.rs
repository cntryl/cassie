//! Common set output types for integer widths and the selected exact numeric families.
use super::DataType;
use cassie_binder::conditional::common_case_type;

pub(in crate::sql::binder) fn common_set_numeric_type(
    left: &DataType,
    right: &DataType,
) -> Option<DataType> {
    if matches!(left, DataType::SmallInt | DataType::Int | DataType::BigInt)
        && matches!(right, DataType::SmallInt | DataType::Int | DataType::BigInt)
    {
        return common_case_type(left.clone(), right.clone());
    }
    crate::types::extended::numeric_types::common(left, right)
}

/// Resolve the left output's descriptor using both operands. Each operation
/// has already selected its own result type before its result becomes an operand.
pub(in crate::sql::binder) fn resolved_set_type(
    left: &DataType,
    right: &DataType,
) -> Option<DataType> {
    if left == &DataType::Null {
        return Some(if right == &DataType::Null {
            DataType::Text
        } else {
            right.clone()
        });
    }
    if right == &DataType::Null {
        return Some(left.clone());
    }
    common_set_numeric_type(left, right)
}

pub(in crate::sql::binder) fn resolve_set_types(
    left: &mut [super::FieldSchema],
    right: &[super::FieldSchema],
) {
    for (left, right) in left.iter_mut().zip(right) {
        if let Some(resolved) = resolved_set_type(&left.data_type, &right.data_type) {
            left.data_type = resolved;
        }
    }
}
