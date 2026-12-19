//! Fixed character width of a stored character array column.

use cassie_core::types::DataType;

/// The declared length of the innermost `CHAR` element of a (possibly
/// nested) array type, or `None` when the type is not an array of fixed
/// character elements.
#[must_use]
pub fn character_array_width(kind: &DataType) -> Option<u32> {
    let DataType::Array(element) = kind else {
        return None;
    };
    let mut element = element.as_ref();
    while let DataType::Array(inner) = element {
        element = inner.as_ref();
    }
    match element {
        DataType::Char { length } => *length,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::character_array_width;
    use cassie_core::types::DataType;

    #[test]
    fn should_report_the_innermost_char_width_through_nested_arrays() {
        // Arrange
        let nested = DataType::Array(Box::new(DataType::Array(Box::new(DataType::Char {
            length: Some(4),
        }))));
        let plain_text = DataType::Array(Box::new(DataType::Text));

        // Act
        let width = character_array_width(&nested);
        let text_width = character_array_width(&plain_text);
        let scalar = character_array_width(&DataType::Char { length: Some(2) });

        // Assert
        assert_eq!(width, Some(4));
        assert_eq!(text_width, None);
        assert_eq!(scalar, None);
    }
}
