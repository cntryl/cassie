//! Column and alias names shared by every row that carries them.
use std::borrow::Borrow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Serialize, Serializer};

/// A column or alias name. Cloning shares the text, so a table's rows hold one
/// copy of each name however many rows there are.
///
/// Query memory charges the text to the operator that creates the name, with
/// [`Self::text_bytes`]. Rows that carry a clone charge only their own slot.
#[derive(Clone, Eq, PartialOrd, Ord)]
pub struct ColumnName(Arc<str>);

/// The reference counts stored next to the text.
const HEADER_BYTES: usize = 2 * std::mem::size_of::<usize>();

impl ColumnName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether both names are clones of one another.
    #[must_use]
    pub fn shares_text(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Heap bytes a new name of `length` bytes takes.
    #[must_use]
    pub const fn text_bytes(length: usize) -> usize {
        length.saturating_add(HEADER_BYTES)
    }
}

impl Deref for ColumnName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ColumnName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for ColumnName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl From<String> for ColumnName {
    fn from(name: String) -> Self {
        Self(name.into())
    }
}

impl From<&String> for ColumnName {
    fn from(name: &String) -> Self {
        Self(name.as_str().into())
    }
}

impl From<&str> for ColumnName {
    fn from(name: &str) -> Self {
        Self(name.into())
    }
}

impl From<ColumnName> for String {
    fn from(name: ColumnName) -> Self {
        name.as_str().to_owned()
    }
}

impl PartialEq for ColumnName {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl std::hash::Hash for ColumnName {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for ColumnName {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for ColumnName {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for ColumnName {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<ColumnName> for str {
    fn eq(&self, other: &ColumnName) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<ColumnName> for &str {
    fn eq(&self, other: &ColumnName) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<ColumnName> for String {
    fn eq(&self, other: &ColumnName) -> bool {
        self == other.as_str()
    }
}

impl fmt::Debug for ColumnName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), formatter)
    }
}

impl fmt::Display for ColumnName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), formatter)
    }
}

impl Serialize for ColumnName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::ColumnName;

    #[test]
    fn should_share_the_text_of_a_cloned_name() {
        // Arrange
        let name = ColumnName::from("amount");

        // Act
        let copy = name.clone();

        // Assert
        assert!(std::ptr::eq(name.as_str(), copy.as_str()));
        assert_eq!(copy, "amount");
    }

    #[test]
    fn should_find_a_name_by_its_text_in_a_hash_map() {
        // Arrange
        let names = std::collections::HashMap::from([(ColumnName::from("amount"), 1)]);

        // Act
        let found = names.get("amount");

        // Assert
        assert_eq!(found, Some(&1));
    }
}
