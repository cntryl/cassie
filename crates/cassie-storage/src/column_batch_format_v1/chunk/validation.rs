use super::{invalid, scalar_bytes, LogicalType, MAX_VALUE_COUNT};
use crate::StorageCodecError;

pub(in crate::column_batch_format_v1) fn validate_scalar(
    logical_type: LogicalType,
    value: &serde_json::Value,
) -> Result<(), StorageCodecError> {
    scalar_bytes(logical_type, value).map(|_| ())
}

pub(in crate::column_batch_format_v1) fn validity_bitmap(values: &[serde_json::Value]) -> Vec<u8> {
    let mut validity = vec![0_u8; values.len().div_ceil(8)];
    for (position, value) in values.iter().enumerate() {
        if !value.is_null() {
            validity[position / 8] |= 1_u8 << (position % 8);
        }
    }
    validity
}

pub(in crate::column_batch_format_v1) fn validate_validity(
    validity: &[u8],
    value_count: usize,
    null_count: usize,
) -> Result<(), StorageCodecError> {
    if !value_count.is_multiple_of(8) {
        let trailing_mask = !((1_u8 << (value_count % 8)) - 1);
        if validity
            .last()
            .is_some_and(|byte| byte & trailing_mask != 0)
        {
            return Err(invalid("non-zero trailing validity bits"));
        }
    }
    let valid_count = validity
        .iter()
        .map(|byte| byte.count_ones() as usize)
        .try_fold(0usize, usize::checked_add)
        .ok_or_else(|| invalid("column-batch validity count overflow"))?;
    if value_count.saturating_sub(valid_count) != null_count {
        return Err(invalid("column-batch null count mismatch"));
    }
    Ok(())
}

pub(in crate::column_batch_format_v1) fn bit_is_set(bitmap: &[u8], position: usize) -> bool {
    bitmap
        .get(position / 8)
        .is_some_and(|byte| byte & (1_u8 << (position % 8)) != 0)
}

pub(in crate::column_batch_format_v1) fn validate_count(
    count: usize,
) -> Result<(), StorageCodecError> {
    if count > MAX_VALUE_COUNT {
        return Err(invalid("column-batch value count exceeds limit"));
    }
    Ok(())
}

pub(in crate::column_batch_format_v1) fn checked_count(
    count: u32,
) -> Result<usize, StorageCodecError> {
    let count =
        usize::try_from(count).map_err(|_| invalid("column-batch count conversion overflow"))?;
    validate_count(count)?;
    Ok(count)
}

pub(in crate::column_batch_format_v1) fn checked_length(
    length: u32,
    maximum: usize,
) -> Result<usize, StorageCodecError> {
    let length =
        usize::try_from(length).map_err(|_| invalid("column-batch length conversion overflow"))?;
    if length > maximum {
        return Err(invalid("column-batch length exceeds limit"));
    }
    Ok(length)
}

pub(in crate::column_batch_format_v1) fn checked_u64_length(
    length: u64,
    maximum: usize,
) -> Result<usize, StorageCodecError> {
    let length =
        usize::try_from(length).map_err(|_| invalid("column-batch length conversion overflow"))?;
    if length > maximum {
        return Err(invalid("column-batch length exceeds limit"));
    }
    Ok(length)
}
