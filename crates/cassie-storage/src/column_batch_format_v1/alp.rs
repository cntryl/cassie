use crate::StorageCodecError;
use cassie_core::types::{extended::temporal::tokens::truncate_f64, numeric::i64_to_f64};

use super::binary::{invalid, write_i64, write_u32, Reader};
use super::bitpack;
use super::chunk::{checked_count, BLOCK_LEN};

const MAX_SCALE: u8 = 18;

pub(super) fn encode(values: &[&serde_json::Value]) -> Result<Vec<u8>, StorageCodecError> {
    let mut selected = None;
    for scale in 0..=MAX_SCALE {
        let Some(scaled) = values
            .iter()
            .map(|value| scale_value(value, scale))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let payload = encode_scaled(&scaled, scale)?;
        if selected
            .as_ref()
            .is_none_or(|(_, current): &(u8, Vec<u8>)| payload.len() < current.len())
        {
            selected = Some((scale, payload));
        }
    }
    selected
        .map(|(_, payload)| payload)
        .ok_or_else(|| invalid("ALP requires finite exactly representable values"))
}

pub(super) fn decode(
    payload: &[u8],
    count: usize,
) -> Result<Vec<serde_json::Value>, StorageCodecError> {
    decode_f64(payload, count)?
        .into_iter()
        .map(json_value)
        .collect()
}

pub(super) fn json_value(value: f64) -> Result<serde_json::Value, StorageCodecError> {
    serde_json::Number::from_f64(value)
        .map(serde_json::Value::Number)
        .ok_or_else(|| invalid("invalid ALP decoded float"))
}

pub(super) fn decode_f64(payload: &[u8], count: usize) -> Result<Vec<f64>, StorageCodecError> {
    let (scale, scaled) = decode_scaled(payload, count)?;
    let factor = scale_factor(scale);
    Ok(scaled
        .into_iter()
        .map(|value| i64_to_f64(value) / factor)
        .collect())
}

pub(super) fn decode_scaled(
    payload: &[u8],
    count: usize,
) -> Result<(u8, Vec<i64>), StorageCodecError> {
    let mut reader = Reader::new(payload);
    let scale = reader.read_u8()?;
    if scale > MAX_SCALE || reader.read_u8()? != 0 {
        return Err(invalid("invalid ALP header"));
    }
    let block_count = checked_count(reader.read_u32()?)?;
    let expected_blocks = count.div_ceil(BLOCK_LEN);
    if block_count != expected_blocks {
        return Err(invalid("invalid ALP block count"));
    }
    let mut values = Vec::with_capacity(count);
    for block_index in 0..block_count {
        let block_len = usize::from(reader.read_u8()?);
        let width = reader.read_u8()?;
        let expected_len = if block_index + 1 == block_count {
            count.saturating_sub(block_index * BLOCK_LEN)
        } else {
            BLOCK_LEN
        };
        if block_len == 0 || block_len != expected_len || width > 64 {
            return Err(invalid("invalid ALP block"));
        }
        let base = reader.read_i64()?;
        let packed_len = reader.read_len(payload.len())?;
        bitpack::unpack_each(reader.read_exact(packed_len)?, block_len, width, |delta| {
            let scaled = i128::from(base)
                .checked_add(i128::from(delta))
                .ok_or_else(|| invalid("ALP scaled value overflow"))?;
            let scaled =
                i64::try_from(scaled).map_err(|_| invalid("ALP scaled value exceeds i64"))?;
            values.push(scaled);
            Ok(())
        })?;
    }
    reader.finish()?;
    Ok((scale, values))
}

fn scale_value(value: &serde_json::Value, scale: u8) -> Option<i64> {
    let value = value.as_f64()?;
    if !value.is_finite() || value == 0.0 && value.is_sign_negative() {
        return None;
    }
    let factor = scale_factor(scale);
    let scaled = value * factor;
    if !scaled.is_finite() {
        return None;
    }
    let scaled = truncate_f64(scaled.round_ties_even())?;
    let reconstructed = i64_to_f64(scaled) / factor;
    (reconstructed.to_bits() == value.to_bits()).then_some(scaled)
}

fn encode_scaled(values: &[i64], scale: u8) -> Result<Vec<u8>, StorageCodecError> {
    let mut out = Vec::new();
    out.push(scale);
    out.push(0);
    write_u32(
        &mut out,
        u32::try_from(values.len().div_ceil(BLOCK_LEN))
            .map_err(|_| invalid("too many ALP blocks"))?,
    );
    for block in values.chunks(BLOCK_LEN) {
        let base = *block
            .iter()
            .min()
            .ok_or_else(|| invalid("empty ALP block"))?;
        let deltas = block
            .iter()
            .map(|value| {
                u64::try_from(i128::from(*value) - i128::from(base))
                    .map_err(|_| invalid("ALP delta overflow"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let maximum = deltas.iter().copied().max().unwrap_or(0);
        let width = bitpack::required_bits(maximum);
        let packed = bitpack::pack(&deltas, width)?;
        out.push(u8::try_from(block.len()).map_err(|_| invalid("ALP block is too large"))?);
        out.push(width);
        write_i64(&mut out, base);
        write_u32(
            &mut out,
            u32::try_from(packed.len()).map_err(|_| invalid("ALP block is too large"))?,
        );
        out.extend_from_slice(&packed);
    }
    Ok(out)
}

fn scale_factor(scale: u8) -> f64 {
    10_f64.powi(i32::from(scale))
}

pub fn scale_value_at(value: &serde_json::Value, scale: u8) -> Option<i64> {
    if scale > MAX_SCALE {
        return None;
    }
    scale_value(value, scale)
}

pub fn scaled_to_f64(value: i64, scale: u8) -> f64 {
    i64_to_f64(value) / scale_factor(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal_round_trip(value: f64, scale: u8) -> Option<i64> {
        if scale > MAX_SCALE || value == 0.0 && value.is_sign_negative() {
            return None;
        }
        let factor = 10_f64.powi(i32::from(scale));
        let product = value * factor;
        let integer = format!("{product:.0}").parse::<i64>().ok()?;
        let reconstructed = integer.to_string().parse::<f64>().ok()? / factor;
        (reconstructed.to_bits() == value.to_bits()).then_some(integer)
    }

    #[test]
    fn should_preserve_scale_choices_at_float_boundaries() {
        // Arrange
        let values = [
            -0.0,
            0.0,
            1.25,
            -0.1,
            1e-18,
            1e-19,
            9_007_199_254_740_991.0,
            9_007_199_254_740_992.0,
            -9_223_372_036_854_775_808.0,
            9_223_372_036_854_775_808.0,
            f64::MAX,
        ];
        for scale in 0..=MAX_SCALE + 1 {
            let expected = values.map(|value| decimal_round_trip(value, scale));
            // Act
            let actual = values.map(|value| scale_value_at(&serde_json::Value::from(value), scale));
            // Assert
            assert_eq!(actual, expected, "scale {scale}");
        }
    }

    #[test]
    fn should_match_decimal_rounding_at_reachable_ties() {
        // Arrange
        let tie = f64::from_bits(0x42c4_7ae1_47ae_1471);
        let limit = 9_223_372_036_854_775_808.0_f64;
        let cases = [
            (tie.next_down(), 2, None),
            (tie, 2, Some(4_503_599_627_370_488)),
            (tie.next_up(), 2, Some(4_503_599_627_370_489)),
            (-tie.next_down(), 2, None),
            (-tie, 2, Some(-4_503_599_627_370_488)),
            (-tie.next_up(), 2, Some(-4_503_599_627_370_489)),
            (-0.0, 0, None),
            (0.0, 0, Some(0)),
            ((-limit).next_down(), 0, None),
            (-limit, 0, Some(i64::MIN)),
            ((-limit).next_up(), 0, Some(i64::MIN + 1_024)),
            (limit.next_down(), 0, Some(i64::MAX - 1_023)),
            (limit, 0, None),
            (limit.next_up(), 0, None),
        ];
        assert_eq!(
            (tie * 100.0).to_bits(),
            4_503_599_627_370_488.5_f64.to_bits()
        );
        for (value, scale, expected) in cases {
            // Act
            let actual = scale_value_at(&serde_json::Value::from(value), scale);
            // Assert
            assert_eq!(decimal_round_trip(value, scale), expected);
            assert_eq!(
                actual,
                expected,
                "float bits {:016x} at scale {scale}",
                value.to_bits()
            );
        }
    }

    #[test]
    fn should_preserve_decimal_scale_payloads() {
        // Arrange
        let tie = f64::from_bits(0x42c4_7ae1_47ae_1471);
        let repeated = vec![1.25, 1.25];
        let golden = [
            2, 0, 1, 0, 0, 0, // scale, flags, one block
            2, 0, 125, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // two equal values
        ];
        let blocks = (-64..=64).map(|n| f64::from(n) / 100.0).collect();
        for (values, golden) in [
            (repeated, Some(golden)),
            (blocks, None),
            (vec![-tie, tie, tie.next_up()], None),
        ] {
            let expected = (0..=MAX_SCALE)
                .filter_map(|scale| {
                    let scaled = values
                        .iter()
                        .map(|value| decimal_round_trip(*value, scale))
                        .collect::<Option<Vec<_>>>()?;
                    Some(encode_scaled(&scaled, scale).expect("persisted ALP blocks"))
                })
                .min_by_key(Vec::len)
                .expect("eligible decimal scale");
            let json = values
                .into_iter()
                .map(serde_json::Value::from)
                .collect::<Vec<_>>();
            let borrowed = json.iter().collect::<Vec<_>>();
            // Act
            let actual = encode(&borrowed).expect("encode ALP payload");
            // Assert
            assert_eq!(actual, expected);
            if let Some(golden) = golden {
                assert_eq!(actual, golden);
            }
        }
    }

    #[test]
    fn should_preserve_decoded_float_bits_across_scale_boundaries() {
        // Arrange
        let boundary = 1_i64 << 53;
        let values = [
            i64::MIN,
            -boundary - 1,
            -boundary,
            -boundary + 1,
            -1,
            0,
            1,
            boundary - 1,
            boundary,
            boundary + 1,
            i64::MAX,
        ];
        for scale in 0..=MAX_SCALE {
            let payload = encode_scaled(&values, scale).expect("valid ALP block");
            let factor = 10_f64.powi(i32::from(scale));
            let expected = values.map(|value| {
                (value.to_string().parse::<f64>().expect("integer") / factor).to_bits()
            });
            // Act
            let floats = decode_f64(&payload, values.len()).expect("float decode");
            let json = decode(&payload, values.len()).expect("JSON decode");
            // Assert
            assert_eq!(floats.len(), expected.len());
            assert_eq!(json.len(), expected.len());
            for (index, bits) in expected.into_iter().enumerate() {
                assert_eq!(floats[index].to_bits(), bits);
                assert_eq!(json[index].as_f64().expect("number").to_bits(), bits);
            }
        }
    }

    #[test]
    fn should_retain_the_earliest_scale_when_payload_lengths_tie() {
        // Arrange
        let values = [1.25, 1.25];
        let expected = values.map(|value| decimal_round_trip(value, 2).expect("exact hundredths"));
        let json = values.map(serde_json::Value::from);
        // Act
        let payload = encode(&json.each_ref()).expect("exact ALP values");
        // Assert
        assert_eq!(
            payload,
            encode_scaled(&expected, 2).expect("baseline block")
        );
    }

    #[test]
    fn should_preserve_validation_errors_for_malformed_payloads() {
        // Arrange
        let mut trailing = encode_scaled(&[1], 0).expect("single value");
        trailing.push(0);
        for payload in [trailing, vec![MAX_SCALE + 1, 0]] {
            let expected = decode_scaled(&payload, 1).unwrap_err();
            // Act
            let float_error = decode_f64(&payload, 1).unwrap_err();
            let json_error = decode(&payload, 1).unwrap_err();
            // Assert
            assert_eq!(float_error, expected);
            assert_eq!(json_error, expected);
        }
    }

    #[test]
    fn should_match_rust_integer_conversion_at_rounding_boundaries() {
        // Arrange
        let values = [
            i64::MIN,
            i64::MIN + 1,
            -(1_i64 << 53) - 1,
            -(1_i64 << 53),
            -(1_i64 << 53) + 1,
            -1,
            0,
            1,
            (1_i64 << 53) - 1,
            1_i64 << 53,
            (1_i64 << 53) + 1,
            i64::MAX - 1,
            i64::MAX,
        ];

        // Act
        let converted = values.map(i64_to_f64);
        let expected = values.map(|value| {
            value
                .to_string()
                .parse::<f64>()
                .expect("every i64 should parse as f64")
        });

        // Assert
        assert_eq!(converted.map(f64::to_bits), expected.map(f64::to_bits));
    }
}
