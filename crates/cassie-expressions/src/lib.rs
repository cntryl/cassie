//! Scalar SQL functions independent of the executor's row representation.

pub mod encoding;
pub mod eval;
pub mod functions;
pub mod interval_template;
pub mod json;
pub mod json_unique_keys;
pub mod like;
pub mod math;
pub mod number_format;
#[doc(hidden)]
pub mod prepared;
pub mod regex;
pub mod values;

#[cfg(test)]
mod tests {
    #[test]
    fn should_match_escaped_wildcards_after_a_multibyte_character() {
        // Arrange
        let pattern = r"_\%\_";

        // Act
        let matched = super::like::like_matches("é%_", pattern);

        // Assert
        assert_eq!(matched, Ok(true));
    }
}
