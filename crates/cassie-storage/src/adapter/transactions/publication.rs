//! Whether COMMIT of a transaction overlay has anything to publish.

use super::StorageOverlay;

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;

impl StorageOverlay {
    /// Whether committing this overlay publishes nothing: it stages no row,
    /// range, or sequence restart. A published sequence's `nextval` advances
    /// its owner directly and leaves no change here.
    #[must_use]
    pub fn publishes_nothing(&self) -> bool {
        !self.has_changes() && self.restarted_sequences.is_empty()
    }
}
