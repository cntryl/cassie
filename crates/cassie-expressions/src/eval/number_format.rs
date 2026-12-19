//! `to_number(text, text)`: reads a number through a numeric template.
use cassie_core::types::extended::numeric::Numeric;
use cassie_core::types::extended::TypeInputError;

fn invalid(message: String) -> TypeInputError {
    TypeInputError::new("22P02", message)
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

/// `to_number`: digits, one decimal point (`.`/`D` in the template) and a
/// sign (`-`, or `(...)` with `PR`) are read; grouping and fill characters
/// are skipped.
/// Reads `input` through the `to_number` template.
///
/// # Errors
///
/// Returns SQLSTATE 22P02 when the input does not match the template.
pub fn to_number(input: &str, template: &str) -> Result<Numeric, TypeInputError> {
    let contains_pair = |pair: &[u8]| {
        template
            .as_bytes()
            .windows(2)
            .any(|bytes| bytes.eq_ignore_ascii_case(pair))
    };
    if contains_pair(b"RN") {
        return roman(input).map(Numeric::from_i64);
    }
    let decimal = template
        .bytes()
        .any(|byte| matches!(byte, b'.' | b'D' | b'd'));
    let mut digits = String::new();
    let mut fraction = None::<usize>;
    let mut negative = false;
    let mut saw_parenthesis = false;
    for c in input.chars() {
        match c {
            '0'..='9' => digits.push(c),
            '.' if decimal && fraction.is_none() => fraction = Some(digits.len()),
            '-' => negative = true,
            '(' => saw_parenthesis = true,
            _ => {}
        }
    }
    if digits.is_empty() {
        return Err(invalid(format!(
            "invalid input syntax for type numeric: \"{input}\""
        )));
    }
    let scale = fraction.map_or(0, |position| digits.len() - position);
    let mantissa = digits.parse::<num_bigint::BigInt>().map_err(|_| {
        invalid(format!(
            "invalid input syntax for type numeric: \"{input}\""
        ))
    })?;
    let mantissa = if negative || (saw_parenthesis && contains_pair(b"PR")) {
        -mantissa
    } else {
        mantissa
    };
    Ok(Numeric::finite(
        mantissa,
        u32::try_from(scale).unwrap_or(u32::MAX),
    ))
}

#[cfg(test)]
mod tests {
    use super::to_number;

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
}
