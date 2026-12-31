//! State of a transaction's pending `TRUNCATE` (#1921, #1923).
//!
//! A staged truncate deletes key ranges at COMMIT. Each committed write batch
//! advances its table's generation, so a generation that changed after the
//! truncate observed it identifies a concurrently acknowledged write that the
//! range deletion would otherwise remove.

use super::StorageOverlay;

impl StorageOverlay {
    /// Records the committed write generation `collection` had when this
    /// transaction truncated it. `collection` is the storage-canonical name
    /// that other sessions know the table by, whatever name this transaction
    /// gave it. Generation keys keep quoted identifiers' case, so it is stored
    /// exactly.
    /// A later truncate of the same table replaces the earlier observation,
    /// because that statement deletes every row it can see.
    pub fn record_truncate_generation(&mut self, collection: &str, generation: u64) {
        self.truncate_generations
            .insert(collection.to_owned(), generation);
    }

    /// Records that this transaction truncated the table with `storage_id`,
    /// whatever name the transaction gives it before COMMIT.
    pub fn record_truncated_relation(&mut self, storage_id: u64) {
        self.truncated_relations.insert(storage_id);
    }

    /// Whether this transaction truncated the table with `storage_id`.
    #[must_use]
    pub fn truncates_relation(&self, storage_id: u64) -> bool {
        self.truncated_relations.contains(&storage_id)
    }

    /// Storage identities of the tables cleared by a pending truncate.
    pub fn truncated_relations(&self) -> impl Iterator<Item = u64> + '_ {
        self.truncated_relations.iter().copied()
    }

    /// Whether a staged range deletion already covers `key`.
    ///
    /// Such a key's first change in this transaction was the range deletion,
    /// which asserts no committed preimage. A later staged write to the key
    /// (for example `DROP TABLE` or `ADD COLUMN` metadata after `TRUNCATE`)
    /// must not record the range-deleted view as committed state (#1923).
    /// Concurrent row writes to truncated tables are fenced by their write
    /// generation and concurrent DDL by catalog publication.
    pub(crate) fn stages_range_covering(&self, key: &[u8]) -> bool {
        self.ranges
            .iter()
            .any(|(start, end)| start.as_slice() <= key && key < end.as_slice())
    }

    /// Tables cleared by a pending truncate, with the generation each had.
    pub fn truncate_generations(&self) -> impl Iterator<Item = (&str, u64)> {
        self.truncate_generations
            .iter()
            .map(|(collection, generation)| (collection.as_str(), *generation))
    }

    /// Stages the deletion of a key range as `TRUNCATE` stages it.
    #[cfg(test)]
    pub(in crate::adapter) fn stage_truncated_range_for_test(
        &mut self,
        start: Vec<u8>,
        end: Vec<u8>,
    ) {
        self.truncated_ranges.insert((start.clone(), end.clone()));
        self.stage_ranges([(start, end)]);
    }
}

#[cfg(test)]
mod tests {
    use super::StorageOverlay;

    #[test]
    fn should_keep_the_latest_generation_per_exact_table_name() {
        // Arrange
        let mut overlay = StorageOverlay::default();

        // Act
        overlay.record_truncate_generation("db.public.Victim", 3);
        overlay.record_truncate_generation("db.public.Victim", 5);
        overlay.record_truncate_generation("db.public.victim", 7);

        // Assert
        assert_eq!(
            overlay.truncate_generations().collect::<Vec<_>>(),
            vec![("db.public.Victim", 5), ("db.public.victim", 7)]
        );
    }

    #[test]
    fn should_report_only_keys_inside_a_staged_range() {
        // Arrange
        let mut overlay = StorageOverlay::default();

        // Act
        overlay.stage_ranges([(b"b".to_vec(), b"d".to_vec())]);

        // Assert
        assert!(!overlay.stages_range_covering(b"a"));
        assert!(overlay.stages_range_covering(b"b"));
        assert!(overlay.stages_range_covering(b"c\xff"));
        assert!(!overlay.stages_range_covering(b"d"));
    }

    #[test]
    fn should_distinguish_overlays_by_their_truncate_generations() {
        // Arrange
        let base = StorageOverlay::default();
        let mut truncated = StorageOverlay::default();

        // Act
        truncated.record_truncate_generation("db.public.victim", 0);

        // Assert
        assert_ne!(base, truncated);
    }
}
