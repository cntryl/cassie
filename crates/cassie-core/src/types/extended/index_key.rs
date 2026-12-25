//! Order-preserving, value-canonical index keys for `numeric`, `real`, dates
//! and intervals.
//!
//! Scalar-index and unique-reservation keys are built from JSON carriers, and a
//! `numeric` carrier may be the text `"1.0"` or the integer `1` for equal
//! values, with unrelated tags and text order. These helpers rewrite a carrier
//! to a printable string whose byte order is the numeric order and which is
//! identical for equal values (`1.0`, `1.00` and `1`), so one key serves
//! equality, range bounds, index order and uniqueness.

use super::numeric::{self, NumericKey};
use super::{real, ExtendedType};
use crate::types::semantic::compare_values;
use crate::types::{DataType, Value};
use std::borrow::Cow;
use std::cmp::Ordering;

/// Exponents are biased so the fixed-width hex text orders as the signed value.
const EXPONENT_BIAS: i64 = 1 << 62;
/// Sorts after every digit and every complemented digit.
const NEGATIVE_TERMINATOR: char = '~';

fn complement_hex(text: &str) -> String {
    text.chars()
        .map(|digit| {
            digit
                .to_digit(16)
                .and_then(|value| char::from_digit(15 - value, 16))
                .unwrap_or(digit)
        })
        .collect()
}

/// The key text of a canonical `numeric` key.
#[must_use]
pub(crate) fn numeric_key_text(key: &NumericKey) -> String {
    match key {
        NumericKey::NegInfinity => "0".to_string(),
        NumericKey::Infinity => "4".to_string(),
        NumericKey::NaN => "5".to_string(),
        NumericKey::Finite { mantissa, exponent } => {
            let digits = mantissa.magnitude().to_string();
            if digits == "0" {
                return "2".to_string();
            }
            let digit_count = i64::try_from(digits.len()).unwrap_or(i64::MAX);
            let scientific = exponent.saturating_add(digit_count - 1);
            let biased = u64::try_from(scientific.saturating_add(EXPONENT_BIAS)).unwrap_or(0);
            let exponent_hex = format!("{biased:016x}");
            if mantissa.sign() == num_bigint::Sign::Minus {
                let complemented_digits: String = digits
                    .chars()
                    .map(|digit| char::from(b'9' - (digit as u8 - b'0')))
                    .collect();
                format!(
                    "1{}{complemented_digits}{NEGATIVE_TERMINATOR}",
                    complement_hex(&exponent_hex)
                )
            } else {
                format!("3{exponent_hex}{digits}")
            }
        }
    }
}

/// The key text of a double: equal values (`-0` and `0`) share a key, NaN
/// sorts last, as PostgreSQL orders floats.
#[must_use]
pub(crate) fn float_key_text(value: f64) -> String {
    let bits = if value.is_nan() {
        u64::MAX
    } else {
        let value = if value == 0.0 { 0.0 } else { value };
        if value.is_sign_negative() {
            !value.to_bits()
        } else {
            value.to_bits() | (1 << 63)
        }
    };
    format!("{bits:016x}")
}

fn carrier_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The index carrier of a stored or probed `numeric` value.
#[must_use]
pub fn numeric_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    let parsed = numeric::parse_text(&carrier_text(value)?).ok()?;
    Some(serde_json::Value::String(numeric_key_text(
        &parsed.order_key(),
    )))
}

/// Whether a probe constant reaches `numeric_index_carrier` without losing
/// digits. A JSON float has been rounded to a double, so it is trusted only
/// when its shortest text has at most 15 significant digits, which every
/// decimal of that length round-trips through.
#[must_use]
pub fn numeric_probe_is_lossless(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(_) => true,
        serde_json::Value::Number(number) if number.is_i64() || number.is_u64() => true,
        serde_json::Value::Number(number) => {
            let text = number.to_string();
            let mantissa = text.split(['e', 'E']).next().unwrap_or_default();
            let digits = mantissa
                .chars()
                .filter(char::is_ascii_digit)
                .skip_while(|digit| *digit == '0')
                .count();
            digits <= 15
        }
        _ => false,
    }
}

/// The index carrier of a `double precision` value that is no number. Its key
/// orders before the keys of all fractions, where a string orders after them:
/// an integer stands for `-Infinity`.
#[must_use]
pub fn float_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    (value.as_str() == Some("-Infinity")).then(|| i64::MIN.into())
}

/// The index carrier of a stored `real` value, which is exactly its `f32`.
#[must_use]
pub fn real_stored_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    let float = match value {
        serde_json::Value::String(text) => f64::from(real::parse_text(text).ok()?),
        serde_json::Value::Number(number) => f64::from(real::from_f64(number.as_f64()?, "").ok()?),
        _ => return None,
    };
    Some(serde_json::Value::String(float_key_text(float)))
}

/// The index carrier of a `real` probe, which SQL compares as a double.
#[must_use]
pub fn real_probe_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    let float = match value {
        serde_json::Value::String(text) => f64::from(real::parse_text(text).ok()?),
        serde_json::Value::Number(number) => number.as_f64()?,
        _ => return None,
    };
    Some(serde_json::Value::String(float_key_text(float)))
}

/// The most digits a year has, so that padded years order as numbers.
const YEAR_DIGITS: usize = 7;
const LARGEST_YEAR: u32 = 9_999_999;

/// Whether an index orders `data_type` with [`date_index_carrier`].
#[must_use]
pub fn is_keyed_by_date(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Date
            | DataType::Timestamp
            | DataType::Extended(
                ExtendedType::Date
                    | ExtendedType::Timestamp { .. }
                    | ExtendedType::TimestampTz { .. }
            )
    )
}

/// The index carrier of the canonical text of a date or timestamp. `None` when
/// that text sorts by time as it is, which holds for the years 1 to 9999 and
/// for the infinities. Other years are marked, so that they sort before or
/// after all of those, and padded, so that they sort among themselves.
#[must_use]
pub fn date_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    marked_year_text(value.as_str()?).map(serde_json::Value::String)
}

/// Orders two stored values of one column. The text of a date or timestamp does
/// not sort by time for every year, so a `dated` column is compared by time.
#[must_use]
pub fn compare_stored_values(left: &Value, right: &Value, dated: bool) -> Ordering {
    match (left, right) {
        (Value::String(left), Value::String(right)) if dated => {
            date_order_text(left).cmp(&date_order_text(right))
        }
        _ => compare_values(left, right),
    }
}

fn date_order_text(text: &str) -> Cow<'_, str> {
    marked_year_text(text).map_or(Cow::Borrowed(text), Cow::Owned)
}

/// The carrier of a date or timestamp text that does not sort by time itself.
fn marked_year_text(text: &str) -> Option<String> {
    let (text, before_christ) = match text.strip_suffix(" BC") {
        Some(text) => (text, true),
        None => (text, false),
    };
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (year, rest) = text.split_at(digits);
    if !rest.starts_with('-') || !(before_christ || digits > 4) {
        return None;
    }
    let year = year
        .parse::<u32>()
        .ok()
        .filter(|year| *year <= LARGEST_YEAR)?;
    Some(if before_christ {
        // `/` sorts between `-infinity` and the digits. Later years come first.
        format!("/{:0YEAR_DIGITS$}{rest}", LARGEST_YEAR - year)
    } else {
        // `A` sorts between the digits and `infinity`.
        format!("A{year:0YEAR_DIGITS$}{rest}")
    })
}

/// The text that [`date_index_carrier`] made `carrier` from. `None` when it
/// left that text as it was.
#[must_use]
pub fn date_index_carrier_text(carrier: &serde_json::Value) -> Option<serde_json::Value> {
    let text = carrier.as_str()?;
    let before_christ = text.starts_with('/');
    let (year, rest) = text
        .strip_prefix(['/', 'A'])?
        .split_at_checked(YEAR_DIGITS)?;
    let year = year.parse::<u32>().ok()?;
    Some(serde_json::Value::String(if before_christ {
        format!("{:04}{rest} BC", LARGEST_YEAR.checked_sub(year)?)
    } else {
        format!("{year}{rest}")
    }))
}

/// Makes every interval's ordering value positive. It needs 74 bits.
const INTERVAL_BIAS: i128 = 1 << 79;

/// The index carrier of a stored or probed `interval`. PostgreSQL compares
/// intervals with days of 24 hours and months of 30 days, so `24 hours` and
/// `1 day` are printed differently but share a key.
#[must_use]
pub fn interval_index_carrier(value: &serde_json::Value) -> Option<serde_json::Value> {
    let kind = ExtendedType::Interval { typmod: -1 };
    let crate::types::typed::TypedValue::Interval(interval) =
        kind.parse_text(value.as_str()?).ok()?
    else {
        return None;
    };
    Some(serde_json::Value::String(format!(
        "{:020x}",
        interval.order_key() + INTERVAL_BIAS
    )))
}

/// Whether index and uniqueness keys of `data_type` were made from the text a
/// statement wrote, instead of the stored one, before layout v8.
#[must_use]
pub fn was_keyed_as_written(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Extended(kind) => !matches!(kind, ExtendedType::Numeric(_) | ExtendedType::Real),
        _ => false,
    }
}

/// The canonical text of a `timestamptz` constant that names the same instant
/// in every session: one that is already in that form.
#[must_use]
pub fn is_canonical_timestamptz(value: &serde_json::Value) -> bool {
    let kind = ExtendedType::TimestampTz { precision: None };
    value.as_str().is_some_and(|text| {
        kind.parse_text(text)
            .is_ok_and(|value| value.text() == text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date_key(kind: ExtendedType, text: &str) -> String {
        let value = kind.parse_text(text).expect("date or timestamp").to_json();
        let key = date_index_carrier(&value).unwrap_or(value);
        key.as_str().expect("key text").to_owned()
    }

    #[test]
    fn should_order_interval_keys_by_length() {
        // Arrange
        let ascending = [
            "-infinity",
            "-178000000 years",
            "-1 day",
            "-00:00:01",
            "0",
            "00:00:00.000001",
            "23:59:59",
            "1 day",
            "29 days 23:59:59",
            "1 mon",
            "178000000 years",
            "infinity",
        ];

        // Act
        let keys = ascending.map(|text| interval_index_carrier(&text.into()).expect("interval"));

        // Assert
        let texts = keys.each_ref().map(|key| key.as_str().expect("key text"));
        assert!(texts.windows(2).all(|pair| pair[0] < pair[1]), "{texts:?}");
        assert!(texts.iter().all(|text| text.len() == 20), "{texts:?}");
    }

    #[test]
    fn should_give_equal_intervals_one_key() {
        // Arrange
        let equal = [("24 hours", "1 day"), ("30 days", "1 mon"), ("60", "1 min")];

        for (left, right) in equal {
            // Act
            let keys = [left, right].map(|text| interval_index_carrier(&text.into()));

            // Assert
            assert!(keys[0].is_some());
            assert_eq!(keys[0], keys[1], "{left} and {right}");
        }
    }

    #[test]
    fn should_order_date_keys_by_time() {
        // Arrange
        let ascending = [
            "-infinity",
            "4713-11-24 BC",
            "0044-03-15 BC",
            "0044-03-16 BC",
            "0001-12-31 BC",
            "0001-01-01",
            "2024-01-01",
            "9999-12-31",
            "10000-01-01",
            "12024-01-01",
            "100000-01-01",
            "5874897-12-31",
            "infinity",
        ];

        // Act
        let keys = ascending.map(|text| date_key(ExtendedType::Date, text));

        // Assert
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{keys:?}");
    }

    #[test]
    fn should_order_timestamptz_keys_by_time() {
        // Arrange
        let ascending = [
            "-infinity",
            "0044-03-15 12:00:00+00 BC",
            "0044-03-15 12:00:00.5+00 BC",
            "0001-01-01 00:00:00+00",
            "2024-01-01 11:59:59.999999+00",
            "2024-01-01 12:00:00+00",
            "2024-01-01 12:00:00.000001+00",
            "2024-01-01 12:00:00.5+00",
            "2024-01-01 12:00:00.55+00",
            "2024-01-01 12:00:01+00",
            "9999-12-31 23:59:59+00",
            "9999-12-31 23:59:59-05",
            "294276-12-31 23:59:59+00",
            "infinity",
        ];

        // Act
        let keys =
            ascending.map(|text| date_key(ExtendedType::TimestampTz { precision: None }, text));

        // Assert
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{keys:?}");
    }

    #[test]
    fn should_recover_the_text_a_date_key_was_made_from() {
        // Arrange
        let texts = [
            "4713-11-24 BC",
            "0044-03-15 12:00:00.5+00 BC",
            "10000-01-01",
            "294276-12-31 23:59:59+00",
        ]
        .map(|text| serde_json::json!(text));

        // Act
        let recovered = texts
            .each_ref()
            .map(|text| date_index_carrier(text).and_then(|key| date_index_carrier_text(&key)));

        // Assert
        assert_eq!(recovered, texts.map(Some));
    }

    #[test]
    fn should_keep_the_text_of_dates_that_already_sort_by_time() {
        // Arrange
        let texts = [
            "0001-01-01",
            "9999-12-31",
            "2024-01-01T12:00:00.000000Z",
            "2024-01-01 12:00:00+00",
            "infinity",
            "-infinity",
        ];

        // Act
        let carriers = texts.map(|text| date_index_carrier(&serde_json::json!(text)));

        // Assert
        assert_eq!(carriers, [const { None }; 6]);
    }

    #[test]
    fn should_recognize_timestamptz_text_that_no_session_reads_differently() {
        // Arrange
        let texts = [
            ("2024-01-01 12:00:00+00", true),
            ("infinity", true),
            ("2024-01-01 12:00:00", false),
            ("2024-01-01 12:00:00+02", false),
            ("2024-01-01", false),
            ("today", false),
        ];

        // Act
        let recognized = texts.map(|(text, _)| is_canonical_timestamptz(&serde_json::json!(text)));

        // Assert
        assert_eq!(recognized, texts.map(|(_, canonical)| canonical));
    }

    fn key(text: &str) -> String {
        numeric_index_carrier(&serde_json::Value::String(text.to_string()))
            .and_then(|value| value.as_str().map(str::to_string))
            .expect("numeric key")
    }

    #[test]
    fn should_order_numeric_keys_by_value() {
        // Arrange
        let ascending = [
            "-Infinity",
            "-1000",
            "-10",
            "-2.5",
            "-2",
            "-0.5",
            "0",
            "0.001",
            "1",
            "2",
            "2.5",
            "10",
            "9007199254740992.5",
            "9007199254740993",
            "Infinity",
            "NaN",
        ];

        // Act
        let keys: Vec<String> = ascending.iter().map(|text| key(text)).collect();

        // Assert
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{keys:?}");
    }

    #[test]
    fn should_key_equal_numeric_values_identically() {
        // Arrange
        let carriers = [
            serde_json::json!("1.0"),
            serde_json::json!("1.00"),
            serde_json::json!(1),
        ];

        // Act
        let keys: Vec<_> = carriers.iter().map(numeric_index_carrier).collect();

        // Assert
        assert!(keys.iter().all(|candidate| *candidate == keys[0]));
        assert_eq!(key("0.0"), key("-0"));
    }

    #[test]
    fn should_order_float_keys_by_value() {
        // Arrange
        let ascending = [
            f64::NEG_INFINITY,
            -2.5,
            -0.5,
            0.0,
            0.5,
            2.5,
            1e300,
            f64::INFINITY,
        ];

        // Act
        let keys: Vec<String> = ascending
            .iter()
            .map(|value| float_key_text(*value))
            .collect();

        // Assert
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn should_key_negative_zero_like_zero() {
        // Arrange
        let negative = -0.0_f64;

        // Act
        let key = float_key_text(negative);

        // Assert
        assert_eq!(key, float_key_text(0.0));
    }

    #[test]
    fn should_sort_nan_float_key_after_infinity() {
        // Arrange
        let infinity = float_key_text(f64::INFINITY);

        // Act
        let nan = float_key_text(f64::NAN);

        // Assert
        assert!(infinity < nan);
    }
}
