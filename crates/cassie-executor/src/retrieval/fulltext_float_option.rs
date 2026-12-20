//! Validation of the numeric full-text index options (`k1`, `b`, and field boosts).

/// Why a full-text float option value was rejected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FloatOptionError {
    /// The value does not parse as a floating-point number.
    NotNumeric,
    /// The value parses but is NaN or infinite.
    NotFinite,
    /// The value is finite but outside the accepted range.
    OutOfRange {
        /// The inclusive lower bound.
        min: f64,
        /// The inclusive upper bound, when the option has one.
        max: Option<f64>,
    },
}

/// Parses an optional float option, returning `default` for an absent or blank value.
///
/// # Errors
/// Returns [`FloatOptionError::NotNumeric`] when the trimmed value does not parse,
/// [`FloatOptionError::NotFinite`] for NaN or infinite values, and
/// [`FloatOptionError::OutOfRange`] when the value is below `min` or above `max`.
pub fn parse_float_option(
    value: Option<&str>,
    default: f64,
    min: f64,
    max: Option<f64>,
) -> Result<f64, FloatOptionError> {
    let value = value.unwrap_or("").trim();
    if value.is_empty() {
        return Ok(default);
    }

    let parsed = value
        .parse::<f64>()
        .map_err(|_| FloatOptionError::NotNumeric)?;

    if !parsed.is_finite() {
        return Err(FloatOptionError::NotFinite);
    }

    let valid = if let Some(max) = max {
        parsed >= min && parsed <= max
    } else {
        parsed >= min
    };

    if valid {
        Ok(parsed)
    } else {
        Err(FloatOptionError::OutOfRange { min, max })
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_float_option, FloatOptionError};

    #[test]
    fn should_return_the_default_for_a_blank_value() {
        // Arrange
        let blank = Some("   ");

        // Act
        let parsed = parse_float_option(blank, 1.2, 0.0, None);

        // Assert
        assert_eq!(parsed, Ok(1.2));
    }

    #[test]
    fn should_reject_a_value_outside_the_closed_range() {
        // Arrange
        let above = Some("1.5");

        // Act
        let parsed = parse_float_option(above, 0.75, 0.0, Some(1.0));

        // Assert
        assert_eq!(
            parsed,
            Err(FloatOptionError::OutOfRange {
                min: 0.0,
                max: Some(1.0),
            })
        );
    }

    #[test]
    fn should_reject_a_non_finite_value_before_range_checks() {
        // Arrange
        let infinite = Some("inf");

        // Act
        let parsed = parse_float_option(infinite, 0.75, 0.0, None);

        // Assert
        assert_eq!(parsed, Err(FloatOptionError::NotFinite));
    }
}
