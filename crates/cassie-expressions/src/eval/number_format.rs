//! `to_number(text, text)`: reads a number through a numeric template.
use cassie_core::types::extended::numeric::Numeric;
use cassie_core::types::extended::TypeInputError;
use num_bigint::BigInt;

const SHORT_TEMPLATE_BYTES: usize = 32;
const U64_DECIMAL_DIGITS: usize = 19;

fn invalid(message: String) -> TypeInputError {
    TypeInputError::new("22P02", message)
}

fn invalid_numeric(input: &str) -> TypeInputError {
    invalid(format!(
        "invalid input syntax for type numeric: \"{input}\""
    ))
}

/// Roman numerals (`RN`) up to 3999.
fn roman(input: &str) -> Result<i64, TypeInputError> {
    let text = input.trim().to_ascii_uppercase();
    let value = |c: char| match c {
        'I' => Some(1),
        'V' => Some(5),
        'X' => Some(10),
        'L' => Some(50),
        'C' => Some(100),
        'D' => Some(500),
        'M' => Some(1000),
        _ => None,
    };
    let digits = text
        .chars()
        .map(value)
        .collect::<Option<Vec<i64>>>()
        .filter(|digits| !digits.is_empty())
        .ok_or_else(|| invalid(format!("invalid Roman numeral \"{input}\"")))?;
    let mut total = 0;
    for (index, digit) in digits.iter().enumerate() {
        if digits.get(index + 1).is_some_and(|next| next > digit) {
            total -= digit;
        } else {
            total += digit;
        }
    }
    if !(1..=3999).contains(&total) {
        return Err(invalid(format!("invalid Roman numeral \"{input}\"")));
    }
    Ok(total)
}

fn contains_ascii_pair(template: &str, pair: [u8; 2]) -> bool {
    let bytes = template.as_bytes();
    if bytes.len() <= SHORT_TEMPLATE_BYTES {
        return bytes
            .windows(2)
            .any(|window| window.eq_ignore_ascii_case(&pair));
    }

    // A single ASCII prefix lets the standard string search skip noncandidate bytes.
    let [first, second] = pair;
    [char::from(first), char::from(first.to_ascii_lowercase())]
        .into_iter()
        .any(|prefix| {
            template.match_indices(prefix).any(|(index, _)| {
                bytes
                    .get(index + 1)
                    .is_some_and(|byte| byte.eq_ignore_ascii_case(&second))
            })
        })
}

struct DecimalInput {
    digits: usize,
    scale: usize,
    negative: bool,
    saw_parenthesis: bool,
}

fn scan_decimal(
    input: &str,
    decimal: bool,
    mut push_digit: impl FnMut(u8),
) -> Result<DecimalInput, TypeInputError> {
    let mut digit_count = 0;
    let mut fraction = None;
    let mut negative = false;
    let mut saw_parenthesis = false;
    for byte in input.bytes() {
        match byte {
            b'0'..=b'9' => {
                push_digit(byte);
                digit_count += 1;
            }
            b'.' if decimal && fraction.is_none() => fraction = Some(digit_count),
            b'-' => negative = true,
            b'(' | b'<' => saw_parenthesis = true,
            _ => {}
        }
    }
    if digit_count == 0 {
        return Err(invalid_numeric(input));
    }
    Ok(DecimalInput {
        digits: digit_count,
        scale: fraction.map_or(0, |position| digit_count - position),
        negative,
        saw_parenthesis,
    })
}

/// `to_number`: digits, one decimal point (`.`/`D` in the template) and a
/// sign (`-`, or `(...)` with `PR`) are read; grouping and fill characters
/// are skipped.
/// Reads `input` through the `to_number` template.
///
/// # Errors
///
/// Returns SQLSTATE 22P02 when the input does not match the template.
pub fn to_number(input: &str, template: &str) -> Result<Numeric, TypeInputError> {
    if contains_ascii_pair(template, *b"RN") {
        return roman(input).map(Numeric::from_i64);
    }
    // Quoted text in a template is not a pattern.
    if template
        .split('"')
        .step_by(2)
        .any(|text| text.to_ascii_uppercase().contains("EEEE"))
    {
        return Err(TypeInputError {
            sqlstate: "0A000",
            message: "\"EEEE\" is not supported for input".to_owned(),
        });
    }
    let decimal = template
        .bytes()
        .any(|byte| matches!(byte, b'.' | b'D' | b'd'));
    // Each digit occupies one byte, and every 19-digit magnitude fits in u64.
    let (parsed, mantissa) = if input.len() <= U64_DECIMAL_DIGITS {
        let mut magnitude = 0_u64;
        let parsed = scan_decimal(input, decimal, |byte| {
            magnitude = magnitude * 10 + u64::from(byte - b'0');
        })?;
        (parsed, BigInt::from(magnitude))
    } else {
        let mut digits = String::new();
        let parsed = scan_decimal(input, decimal, |byte| digits.push(char::from(byte)))?;
        let mantissa = digits
            .parse::<BigInt>()
            .map_err(|_| invalid_numeric(input))?;
        (parsed, mantissa)
    };
    let mut mantissa =
        if parsed.negative || (parsed.saw_parenthesis && contains_ascii_pair(template, *b"PR")) {
            -mantissa
        } else {
            mantissa
        };
    let mut scale = parsed.scale;
    let digit_slots = |text: &str| {
        text.bytes()
            .filter(|byte| matches!(byte, b'9' | b'0'))
            .count()
    };
    if let Some((_, fractional)) = template
        .find(['V', 'v'])
        .map(|position| (&template[..position], &template[position + 1..]))
    {
        let fractional_slots = digit_slots(fractional);
        let has_point = input.contains('.');
        if has_point {
            let integer_digits = input
                .bytes()
                .take_while(|byte| *byte != b'.')
                .filter(u8::is_ascii_digit)
                .fold(String::new(), |mut text, byte| {
                    text.push(char::from(byte));
                    text
                });
            mantissa = integer_digits
                .parse::<BigInt>()
                .map_err(|_| invalid_numeric(input))?;
            if parsed.negative || (parsed.saw_parenthesis && contains_ascii_pair(template, *b"PR"))
            {
                mantissa = -mantissa;
            }
        }
        // `PostgreSQL` multiplies by a power of ten that has 16 significant digits.
        mantissa *= BigInt::from(10_u8).pow(16);
        scale = 16 + fractional_slots;
    } else if parsed.digits > digit_slots(template)
        && template.bytes().any(|byte| matches!(byte, b'G' | b'g'))
    {
        let excess = parsed.digits - digit_slots(template);
        mantissa /= BigInt::from(10_u8).pow(u32::try_from(excess).unwrap_or(u32::MAX));
        scale = parsed.scale.saturating_sub(excess);
    }
    Ok(Numeric::finite(
        mantissa,
        u32::try_from(scale).unwrap_or(u32::MAX),
    ))
}

#[cfg(test)]
mod tests {
    use super::{to_number, Numeric, TypeInputError};

    #[test]
    fn should_read_numbers_through_templates_like_postgresql() {
        // Arrange
        let cases = [
            ("XII", "RN", "12"),
            ("XII", "€rN", "12"),
            ("(1.50)", "9d99pR", "-1.50"),
            ("(1.50)", "9D99", "1.50"),
            ("(((1.5)", "9d9Pr", "-1.5"),
            ("(((1.5)", "9d9", "1.5"),
            ("(1.50)", "9pér", "150"),
            ("12,454.8-", "99G999D9S", "-12454.8"),
            ("  -  1 2 . 5", "9999.9", "-12.5"),
        ];

        // Act
        let parsed = cases.map(|(input, template, _)| {
            to_number(input, template)
                .map(|value| value.to_string())
                .ok()
        });

        // Assert
        for (index, (_, _, expected)) in cases.iter().enumerate() {
            assert_eq!(parsed[index].as_deref(), Some(*expected));
        }
    }

    #[test]
    fn should_preserve_exact_numeric_values_across_the_digit_bound() {
        // Arrange
        let cases = [
            ("1.2.00-", "9D999", -1200_i128, 3),
            ("(-0.00)", "9d99PR", 0, 2),
            ("0.00-", "9PR", 0, 0),
            ("1１é2.٣40-", "9d99", -1240, 2),
            ("9999999999999999999", "9", 9_999_999_999_999_999_999, 0),
            ("19999999999999999999", "9", 19_999_999_999_999_999_999, 0),
            ("000000000000000000.1250-", "9D9999", -1250, 4),
            ("000000000000000000.00-", "9D99", 0, 2),
        ];

        // Act
        let parsed = cases.map(|(input, template, _, _)| to_number(input, template));

        // Assert
        for ((input, _, mantissa, scale), output) in cases.into_iter().zip(parsed) {
            assert_eq!(
                output,
                Ok(Numeric::finite(mantissa.into(), scale)),
                "{input}"
            );
        }
    }

    #[test]
    fn should_find_only_adjacent_ascii_template_markers() {
        // Arrange
        let padding = "€".repeat(10);
        let cases = [
            ("XII", "rN", 12_i64, 0),
            ("XII", "RRN", 12, 0),
            ("XII", "pRn", 12, 0),
            ("XII", "r€rn", 12, 0),
            ("(1.20)", "DPpR", -120, 2),
            ("(1.20)", "DPPr", -120, 2),
            ("(1.20)", "DR€NPéRP", 120, 2),
            ("(1.20)", "DrñpＲＲnR", 120, 2),
        ];

        // Act
        let parsed =
            cases.map(|(input, suffix, _, _)| to_number(input, &format!("{padding}{suffix}")));

        // Assert
        for ((_, suffix, mantissa, scale), output) in cases.into_iter().zip(parsed) {
            assert_eq!(
                output,
                Ok(Numeric::finite(mantissa.into(), scale)),
                "{suffix}"
            );
        }
    }

    #[test]
    fn should_preserve_exact_numeric_template_errors() {
        // Arrange
        let long_no_digits = "é".repeat(10);
        let long_roman_template = format!("{}PrN", "€".repeat(11));
        let cases = [
            (
                "(.)",
                "9DPR",
                r#"invalid input syntax for type numeric: "(.)""#.to_owned(),
            ),
            (
                long_no_digits.as_str(),
                "9D",
                format!(r#"invalid input syntax for type numeric: "{long_no_digits}""#),
            ),
            (
                "42",
                long_roman_template.as_str(),
                r#"invalid Roman numeral "42""#.to_owned(),
            ),
        ];

        // Act
        let parsed = cases
            .each_ref()
            .map(|(input, template, _)| to_number(input, template));

        // Assert
        for ((_, _, message), output) in cases.into_iter().zip(parsed) {
            assert_eq!(output, Err(TypeInputError::new("22P02", message)));
        }
    }
}
