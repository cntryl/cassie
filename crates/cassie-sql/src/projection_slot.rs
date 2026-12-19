//! Bound-only references to repeated columns exported by a qualified wildcard.

use crate::column_identifier::ColumnIdentifierPath;

const PREFIX: &str = "\0cassie_projection_slot:";

/// A repeated column exported by a qualified wildcard, by its bound occurrence.
pub struct ProjectionSlot<'a> {
    /// The column spelling the slot refers to.
    pub column: &'a str,
    /// The zero-based occurrence of that column in the wildcard output.
    pub occurrence: usize,
}

/// Encodes the bound name of a repeated wildcard column.
#[must_use]
pub fn encode(column: &str, occurrence: usize) -> String {
    format!("{PREFIX}{occurrence}:{column}")
}

impl<'a> ProjectionSlot<'a> {
    /// Parses a bound slot name, or `None` for an ordinary column name.
    #[must_use]
    pub fn parse(name: &'a str) -> Option<Self> {
        let (occurrence, column) = name.strip_prefix(PREFIX)?.split_once(':')?;
        Some(Self {
            column,
            occurrence: occurrence.parse().ok()?,
        })
    }

    /// Name lookups can include qualified aliases for the same field. Select
    /// within one spelling so aliases do not consume output positions.
    pub fn schema_field<'field, T>(
        &self,
        fields: &'field [T],
        name: impl Fn(&T) -> &str,
    ) -> Option<&'field T> {
        let field = ColumnIdentifierPath::parse(self.column).ok()?;
        let key = field.lookup_key();
        fields
            .iter()
            .filter(|entry| {
                ColumnIdentifierPath::parse(name(entry))
                    .is_ok_and(|candidate| candidate.lookup_key() == key)
            })
            .nth(self.occurrence)
            .or_else(|| {
                fields
                    .iter()
                    .filter(|entry| field.matches_field_name(name(entry)))
                    .nth(self.occurrence)
            })
    }
}
