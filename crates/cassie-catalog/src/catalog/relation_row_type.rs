//! Row type state updates owned by the engine catalog.

use super::{name_matches, Catalog};

impl Catalog {
    /// Whether any table exists and can therefore contribute a row type.
    #[must_use]
    pub fn has_collections(&self) -> bool {
        !self.state.collections().read().is_empty()
    }

    /// Records the layout revision of the row type of table `canonical`.
    pub fn set_row_type_revision(&self, canonical: &str, revision: u64) {
        {
            // A catalog hydrated from storage may key the table by a name
            // that only matches `canonical` by scope.
            let mut collections = self.state.collections().write();
            let key = if collections.contains_key(canonical) {
                Some(canonical.to_owned())
            } else {
                collections
                    .keys()
                    .find(|stored| name_matches(stored, canonical))
                    .cloned()
            };
            if let Some(collection) = key.and_then(|key| collections.get_mut(&key)) {
                collection.row_type_revision = revision;
            }
        }
        self.bump_version();
    }

    /// Raises the layout revision of the table with `storage_id`, which the
    /// caller found under the name `canonical`.
    ///
    /// Alterations outside a transaction can overlap, so an older one may come
    /// last. The revision never falls, and another table that has taken over the
    /// name meanwhile keeps its own (#2011).
    pub fn raise_row_type_revision(&self, canonical: &str, storage_id: u64, revision: u64) {
        {
            let mut collections = self.state.collections().write();
            let keeps_name = collections
                .get(canonical)
                .is_some_and(|collection| collection.storage_id == storage_id);
            let collection = if keeps_name {
                collections.get_mut(canonical)
            } else {
                collections
                    .values_mut()
                    .find(|collection| collection.storage_id == storage_id)
            };
            if let Some(collection) = collection {
                collection.row_type_revision = collection.row_type_revision.max(revision);
            }
        }
        self.bump_version();
    }
}

#[cfg(test)]
#[path = "relation_row_type_tests.rs"]
mod tests;
