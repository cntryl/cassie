use crate::StorageCodecError;

use super::alp;
use super::binary::{invalid, Reader};
use super::chunk::{
    self, bit_is_set, checked_count, checked_length, checked_u64_length, decode_for_blocks,
    scalar_from_bytes, validate_validity, Codec, DecodedChunk, LogicalType, FORMAT_VERSION, MAGIC,
    MAX_CHUNK_BYTES, MAX_DECODED_BYTES, MAX_SCALAR_BYTES,
};

pub(super) fn decode(bytes: &[u8], selection: &[bool]) -> Result<DecodedChunk, StorageCodecError> {
    if bytes.len() > MAX_CHUNK_BYTES {
        return Err(invalid("column-batch chunk exceeds limit"));
    }
    let mut reader = Reader::new(bytes);
    reader.expect_magic(*MAGIC)?;
    if reader.read_u16()? != FORMAT_VERSION {
        return Err(invalid("unsupported column-batch chunk version"));
    }
    let logical_type = LogicalType::from_tag(reader.read_u8()?)?;
    let codec = Codec::from_tag(reader.read_u8()?)?;
    if reader.read_u16()? != 0 {
        return Err(invalid("unsupported column-batch chunk flags"));
    }
    let value_count = checked_count(reader.read_u32()?)?;
    if selection.len() != value_count {
        return Err(invalid("column-batch selection length mismatch"));
    }
    let null_count = checked_count(reader.read_u32()?)?;
    if null_count > value_count {
        return Err(invalid("column-batch null count exceeds value count"));
    }
    let validity_len = checked_length(reader.read_u32()?, MAX_CHUNK_BYTES)?;
    let payload_len = checked_length(reader.read_u32()?, MAX_CHUNK_BYTES)?;
    let decoded_len = checked_u64_length(reader.read_u64()?, MAX_DECODED_BYTES)?;
    if validity_len != value_count.div_ceil(8) {
        return Err(invalid("invalid column-batch validity length"));
    }
    let expected_remaining = validity_len
        .checked_add(payload_len)
        .ok_or_else(|| invalid("column-batch chunk length overflow"))?;
    if reader.remaining() != expected_remaining {
        return Err(invalid("invalid column-batch chunk payload length"));
    }
    let validity = reader.read_exact(validity_len)?;
    validate_validity(validity, value_count, null_count)?;
    let payload = reader.read_exact(payload_len)?;
    reader.finish()?;
    let non_null_count = value_count - null_count;

    let values = match codec {
        Codec::Fsst => {
            decode_selected_fsst_values(logical_type, value_count, validity, payload, selection)?
        }
        Codec::Alp => {
            decode_selected_alp_values(logical_type, validity, payload, selection, non_null_count)?
        }
        Codec::Dictionary => decode_selected_dictionary_values(
            logical_type,
            validity,
            payload,
            selection,
            non_null_count,
        )?,
        _ => {
            let mut decoded = chunk::decode(bytes)?;
            for (position, value) in decoded.values.iter_mut().enumerate() {
                if !selection[position] {
                    *value = serde_json::Value::Null;
                }
            }
            return Ok(decoded);
        }
    };
    Ok(DecodedChunk {
        values,
        logical_type,
        codec,
        encoded_len: bytes.len(),
        decoded_len,
    })
}

fn decode_selected_dictionary_values(
    logical_type: LogicalType,
    validity: &[u8],
    payload: &[u8],
    selection: &[bool],
    non_null_count: usize,
) -> Result<Vec<serde_json::Value>, StorageCodecError> {
    let (dictionary, indices) = decode_dictionary_parts(logical_type, payload, non_null_count)?;
    let mut values = Vec::with_capacity(selection.len());
    let mut non_null_position = 0usize;
    for (position, selected) in selection.iter().copied().enumerate() {
        if !bit_is_set(validity, position) {
            values.push(serde_json::Value::Null);
            continue;
        }
        let dictionary_position = indices
            .get(non_null_position)
            .and_then(|index| usize::try_from(*index).ok())
            .filter(|index| *index < dictionary.len())
            .ok_or_else(|| invalid("column-batch dictionary index out of range"))?;
        non_null_position = non_null_position
            .checked_add(1)
            .ok_or_else(|| invalid("column-batch selection position overflow"))?;
        if selected {
            values.push(dictionary[dictionary_position].clone());
        } else {
            values.push(serde_json::Value::Null);
        }
    }
    if non_null_position != non_null_count {
        return Err(invalid("column-batch decoded count mismatch"));
    }
    Ok(values)
}

fn decode_selected_alp_values(
    logical_type: LogicalType,
    validity: &[u8],
    payload: &[u8],
    selection: &[bool],
    non_null_count: usize,
) -> Result<Vec<serde_json::Value>, StorageCodecError> {
    if logical_type != LogicalType::Float64 {
        return Err(invalid("ALP requires floats"));
    }
    let mut dense = alp::decode_f64(payload, non_null_count)?.into_iter();
    let mut values = Vec::with_capacity(selection.len());
    for (position, selected) in selection.iter().copied().enumerate() {
        if !bit_is_set(validity, position) {
            values.push(serde_json::Value::Null);
            continue;
        }
        let value = dense
            .next()
            .ok_or_else(|| invalid("column-batch decoded value missing"))?;
        values.push(if selected {
            alp::json_value(value)?
        } else {
            serde_json::Value::Null
        });
    }
    if dense.next().is_some() {
        return Err(invalid("trailing decoded column-batch values"));
    }
    Ok(values)
}

fn decode_selected_fsst_values(
    logical_type: LogicalType,
    value_count: usize,
    validity: &[u8],
    payload: &[u8],
    selection: &[bool],
) -> Result<Vec<serde_json::Value>, StorageCodecError> {
    if logical_type != LogicalType::Utf8 {
        return Err(invalid("FSST requires text"));
    }
    let non_null_selection = selection
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(position, selected)| bit_is_set(validity, position).then_some(selected))
        .collect::<Vec<_>>();
    let non_null =
        super::fsst::decode_selected(payload, non_null_selection.len(), &non_null_selection)?;
    restore_validity(value_count, validity, non_null)
}

fn restore_validity(
    value_count: usize,
    validity: &[u8],
    non_null: Vec<serde_json::Value>,
) -> Result<Vec<serde_json::Value>, StorageCodecError> {
    let mut values = Vec::with_capacity(value_count);
    let mut next = non_null.into_iter();
    for position in 0..value_count {
        if bit_is_set(validity, position) {
            values.push(
                next.next()
                    .ok_or_else(|| invalid("column-batch decoded value missing"))?,
            );
        } else {
            values.push(serde_json::Value::Null);
        }
    }
    if next.next().is_some() {
        return Err(invalid("trailing decoded column-batch values"));
    }
    Ok(values)
}

fn decode_dictionary_parts(
    logical_type: LogicalType,
    payload: &[u8],
    count: usize,
) -> Result<(Vec<serde_json::Value>, Vec<u64>), StorageCodecError> {
    let mut reader = Reader::new(payload);
    let dictionary_count = checked_count(reader.read_u32()?)?;
    if dictionary_count > count && count != 0 {
        return Err(invalid("column-batch dictionary exceeds value count"));
    }
    let mut dictionary = Vec::with_capacity(dictionary_count);
    let mut previous: Option<Vec<u8>> = None;
    for _ in 0..dictionary_count {
        let scalar = reader.read_bounded_bytes(MAX_SCALAR_BYTES)?;
        if previous.as_deref().is_some_and(|value| value >= scalar) {
            return Err(invalid("column-batch dictionary is not strictly sorted"));
        }
        dictionary.push(scalar_from_bytes(logical_type, scalar)?);
        previous = Some(scalar.to_vec());
    }
    let indices = decode_for_blocks(&mut reader, count)?;
    reader.finish()?;
    Ok((dictionary, indices))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const ROWS: usize = 145;

    fn nullable_alp_fixture() -> (Vec<Value>, Vec<u8>) {
        let source = (0..ROWS)
            .map(|row| {
                if row.is_multiple_of(10) {
                    Value::Null
                } else {
                    let hundredths = i32::try_from(row).expect("fixture index") - 72;
                    Value::from(f64::from(hundredths) / 100.0)
                }
            })
            .collect::<Vec<_>>();
        let encoded =
            chunk::encode(LogicalType::Float64, &source).expect("encode nullable fixture");
        assert_eq!(encoded.codec, Codec::Alp);
        assert_eq!(encoded.null_count, 15);
        (source, encoded.bytes)
    }

    fn second_alp_block_start(bytes: &[u8]) -> usize {
        let parts = chunk::parse_chunk(bytes).expect("fixture envelope");
        let payload_start = bytes.len() - parts.payload.len();
        let packed_len =
            u32::from_le_bytes(parts.payload[16..20].try_into().expect("block header"));
        payload_start + 20 + usize::try_from(packed_len).expect("fixture block length")
    }

    #[test]
    fn should_select_alp_across_nullable_block_boundaries() {
        // Arrange
        let (source, bytes) = nullable_alp_fixture();
        let none = vec![false; ROWS];
        let all = vec![true; ROWS];
        let sparse = (0..ROWS)
            .map(|row| matches!(row, 0 | 2 | 140 | 142..=144))
            .collect();
        for selection in [none, all, sparse] {
            let expected = source.iter().zip(&selection).map(|(value, selected)| {
                if *selected {
                    value.as_f64().map(f64::to_bits)
                } else {
                    None
                }
            });
            // Act
            let actual = decode(&bytes, &selection).expect("decode ALP selection");
            // Assert
            assert_eq!(actual.codec, Codec::Alp);
            assert_eq!(actual.logical_type, LogicalType::Float64);
            assert_eq!(actual.encoded_len, bytes.len());
            assert!(actual
                .values
                .iter()
                .map(|value| value.as_f64().map(f64::to_bits))
                .eq(expected));
        }
    }

    #[test]
    fn should_reject_masked_alp_block_corruption() {
        // Arrange
        let (_, bytes) = nullable_alp_fixture();
        let second = second_alp_block_start(&bytes);
        let mut invalid_width = bytes.clone();
        invalid_width[second + 1] = 65;
        let mut overflowing_delta = bytes;
        overflowing_delta[(second + 2)..(second + 10)].copy_from_slice(&i64::MAX.to_le_bytes());
        let mut selection = vec![false; ROWS];
        selection[2] = true;
        for (bytes, message) in [
            (invalid_width, "invalid ALP block"),
            (overflowing_delta, "ALP scaled value exceeds i64"),
        ] {
            let expected = chunk::decode(&bytes).unwrap_err();
            // Act
            let actual = decode(&bytes, &selection).unwrap_err();
            // Assert
            assert_eq!(expected, invalid(message));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn should_preserve_alp_selection_error_precedence() {
        // Arrange
        let (_, mut bytes) = nullable_alp_fixture();
        let second = second_alp_block_start(&bytes);
        bytes[second + 1] = 65;
        bytes[6] = LogicalType::Int64 as u8;
        for (selection, message) in [
            (
                vec![true; ROWS - 1],
                "column-batch selection length mismatch",
            ),
            (vec![true; ROWS], "ALP requires floats"),
        ] {
            // Act
            let actual = decode(&bytes, &selection).unwrap_err();
            // Assert
            assert_eq!(actual, invalid(message));
        }
    }
}
