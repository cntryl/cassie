//! Plain-identifier keys for schema field lookup.
//!
//! A plain identifier (`[a-z_][a-z0-9_]*`, optionally behind one plain
//! qualifier) keys to itself, so a stored field name matches it exactly when
//! the names are equal. Every other reference keeps the general matcher in
//! the engine.

/// The lookup key of a plain, optionally singly qualified, identifier, or
/// `None` when the reference needs the general matcher.
#[must_use]
pub fn plain_field_key(field: &str) -> Option<&str> {
    let key = match field.split_once('.') {
        Some((qualifier, key)) if is_plain(qualifier) => key,
        Some(_) => return None,
        None => field,
    };
    is_plain(key).then_some(key)
}

fn is_plain(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_lowercase())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::plain_field_key;

    #[test]
    fn should_key_plain_identifiers_without_declining_reserved_spellings() {
        // Arrange
        let plain = ["name", "net_cents", "_x1", "a.b_2"];
        let other = ["Name", "with space", "1x", "a.B", "x.y.z", "\"quoted\""];

        // Act
        let keys = plain.map(plain_field_key);
        let declined = other.map(plain_field_key);

        // Assert
        assert_eq!(keys[0], Some("name"));
        assert_eq!(keys[1], Some("net_cents"));
        assert_eq!(keys[2], Some("_x1"));
        assert_eq!(keys[3], Some("b_2"));
        assert!(declined.iter().all(Option::is_none));
    }
}
