//! Allocation bounds from the binary parameter shape, before its codec runs.
use std::mem::size_of;

use crate::types::extended::ExtendedType;
use crate::types::{ArrayDimension, Value};
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

use super::{
    binary_codec_for_oid, builtin_array_element_oid, BinaryCodecKind, OID_ARRAY_BASE,
    OID_ARRAY_LIMIT,
};

pub(in crate::pgwire::connection) fn binary(
    input: &[u8],
    oid: i64,
    vector: bool,
) -> Result<usize, CassieError> {
    if vector {
        return Ok(input.len().saturating_sub(4));
    }
    let array_element = if (OID_ARRAY_BASE..OID_ARRAY_LIMIT).contains(&oid) {
        Some(oid - OID_ARRAY_BASE)
    } else {
        builtin_array_element_oid(oid)
    };
    if let Some(element) = array_element {
        // SqlArray converts these inline temporal values to stored text.
        // Admission counts backing capacity, including the formatter's growth
        // when it appends an era, fractional seconds or the final UTC marker.
        let text_bound = binary_codec_for_oid(element)
            .ok()
            .and_then(|codec| match codec.kind {
                BinaryCodecKind::Date | BinaryCodecKind::Time => Some(32),
                BinaryCodecKind::Timestamp => Some(64),
                _ => None,
            });
        return binary_array(input, |field| match text_bound {
            Some(bytes) => Ok(bytes),
            None => binary(field, element, false),
        });
    }
    let Ok(codec) = binary_codec_for_oid(oid) else {
        return Ok(0);
    };
    match codec.kind {
        BinaryCodecKind::Bytea => add(2, mul(2, input.len())?),
        BinaryCodecKind::Text
        | BinaryCodecKind::Bpchar
        | BinaryCodecKind::Varchar
        | BinaryCodecKind::Unknown => Ok(input.len()),
        BinaryCodecKind::Name => Ok(input.len().min(63)),
        BinaryCodecKind::Uuid => Ok(36),
        BinaryCodecKind::Jsonb => {
            let parsed = cassie_runtime::accounted::json::decoded_text_bytes(input)?;
            let rendered = input
                .get(1..)
                .and_then(|text| std::str::from_utf8(text).ok())
                .and_then(|text| crate::types::jsonb::input_text_len(text).ok())
                .unwrap_or(0);
            add(mul(2, parsed)?, mul(4, rendered)?)
        }
        BinaryCodecKind::Json | BinaryCodecKind::JsonPath => mul(
            2,
            cassie_runtime::accounted::json::serialized_decode_bytes(input.len())?,
        ),
        BinaryCodecKind::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }) => {
            Ok(input.len().saturating_sub(4))
        }
        BinaryCodecKind::Extended(ExtendedType::Numeric(_)) => Ok(
            crate::types::extended::numeric::binary_receive_workspace(input),
        ),
        _ => Ok(0),
    }
}

pub(in crate::pgwire::connection) fn read_word(input: &mut &[u8]) -> Option<i32> {
    let (word, remaining) = input.split_first_chunk::<4>()?;
    *input = remaining;
    Some(i32::from_be_bytes(*word))
}

pub(in crate::pgwire::connection) fn binary_array(
    mut input: &[u8],
    mut element_bytes: impl FnMut(&[u8]) -> Result<usize, CassieError>,
) -> Result<usize, CassieError> {
    let Some(dimensions) = read_word(&mut input)
        .and_then(|word| usize::try_from(word).ok())
        .filter(|dimensions| *dimensions <= 6)
    else {
        return Ok(0);
    };
    if read_word(&mut input).is_none() || read_word(&mut input).is_none() {
        return Ok(0);
    }
    let shape = mul(dimensions, size_of::<ArrayDimension>())?;
    let mut count = usize::from(dimensions != 0);
    for _ in 0..dimensions {
        let Some(length) = read_word(&mut input).and_then(|word| usize::try_from(word).ok()) else {
            return Ok(shape);
        };
        if read_word(&mut input).is_none() {
            return Ok(shape);
        }
        let Some(product) = count.checked_mul(length) else {
            return Ok(shape);
        };
        count = product;
    }
    if count > input.len() / size_of::<i32>() {
        return Ok(shape);
    }
    let mut bytes = add(shape, mul(count, size_of::<Value>())?)?;
    for _ in 0..count {
        let Some(length) = read_word(&mut input) else {
            break;
        };
        if length == -1 {
            continue;
        }
        let Some(length) = usize::try_from(length)
            .ok()
            .filter(|length| *length <= input.len())
        else {
            break;
        };
        let (element, rest) = input.split_at(length);
        bytes = add(bytes, element_bytes(element)?)?;
        input = rest;
    }
    Ok(bytes)
}
