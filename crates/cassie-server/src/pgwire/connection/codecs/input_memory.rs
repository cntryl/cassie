//! Allocation bounds from the binary parameter shape, before its codec runs.
use std::mem::size_of;

use crate::app::CassieError;
use crate::executor::retained_memory::{add, mul};
use crate::types::{ArrayDimension, Value};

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
        return binary_array(input, |field| binary(field, element, false));
    }
    let Ok(codec) = binary_codec_for_oid(oid) else {
        return Ok(0);
    };
    use crate::types::extended::ExtendedType;
    match codec.kind {
        BinaryCodecKind::Bytea => add(2, mul(2, input.len())?),
        BinaryCodecKind::Text
        | BinaryCodecKind::Bpchar
        | BinaryCodecKind::Varchar
        | BinaryCodecKind::Unknown => Ok(input.len()),
        BinaryCodecKind::Name => Ok(input.len().min(63)),
        BinaryCodecKind::Uuid => Ok(36),
        BinaryCodecKind::Jsonb => {
            let parsed = crate::runtime::accounted::json::serialized_decode_bytes(input.len())?;
            let rendered = input
                .get(1..)
                .and_then(|text| std::str::from_utf8(text).ok())
                .and_then(|text| crate::types::jsonb::input_text_len(text).ok())
                .unwrap_or(0);
            add(mul(2, parsed)?, mul(4, rendered)?)
        }
        BinaryCodecKind::Json | BinaryCodecKind::JsonPath => mul(
            2,
            crate::runtime::accounted::json::serialized_decode_bytes(input.len())?,
        ),
        BinaryCodecKind::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. }) => {
            Ok(input.len().saturating_sub(4))
        }
        BinaryCodecKind::Extended(ExtendedType::Numeric(_)) => numeric(input),
        _ => Ok(0),
    }
}

fn numeric(input: &[u8]) -> Result<usize, CassieError> {
    let Some((header, words)) = input.split_first_chunk::<8>() else {
        return Ok(0);
    };
    let weight = i16::from_be_bytes([header[2], header[3]]);
    let scale = usize::from(u16::from_be_bytes([header[6], header[7]]));
    let integer_words = usize::try_from(i32::from(weight) + 1).unwrap_or(0);
    // Decimal limb construction, scale alignment and the returned coefficient.
    add(
        32,
        mul(4, add(scale, mul(4, integer_words.max(words.len() / 2))?)?)?,
    )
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
