//! Bound-only references to repeated columns exported by a qualified wildcard.

use super::ColumnIdentifierPath;

const PREFIX: &str = "\0cassie_projection_slot:";

pub(crate) struct ProjectionSlot<'a> {
    pub(crate) column: &'a str,
    pub(crate) occurrence: usize,
}

pub(crate) fn encode(column: &str, occurrence: usize) -> String {
    format!("{PREFIX}{occurrence}:{column}")
}

impl<'a> ProjectionSlot<'a> {
    pub(crate) fn parse(name: &'a str) -> Option<Self> {
        let (occurrence, column) = name.strip_prefix(PREFIX)?.split_once(':')?;
        Some(Self {
            column,
            occurrence: occurrence.parse().ok()?,
        })
    }

    /// Name lookups can include qualified aliases for the same field. Select
    /// within one spelling so aliases do not consume output positions.
    pub(crate) fn schema_field<'field, T>(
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
