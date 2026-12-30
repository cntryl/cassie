use std::collections::HashMap;

use super::Catalog;
use crate::catalog::name_matches;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;

thread_local! {
    static SNAPSHOT_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The key that holds the statistics of `collection`. A table of the default
/// database can be created by its bare name and written by its full one.
fn stored_key(
    cardinality: &HashMap<String, CollectionCardinalityStats>,
    collection: &str,
) -> Option<String> {
    if cardinality.contains_key(collection) {
        return Some(collection.to_string());
    }
    let is_bare = |stored: &str| crate::catalog::local_name(stored) == stored;
    cardinality
        .keys()
        .find(|stored| {
            name_matches(stored, collection) || is_bare(stored) && name_matches(collection, stored)
        })
        .cloned()
}

impl Catalog {
    #[must_use]
    pub fn get_cardinality_stats(&self, collection: &str) -> Option<CollectionCardinalityStats> {
        let cardinality = self.state.objects().cardinality.read();
        cardinality.get(collection).cloned().or_else(|| {
            cardinality
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, stats)| stats.clone())
        })
    }

    #[must_use]
    pub fn cardinality_snapshot(&self) -> HashMap<String, CollectionCardinalityStats> {
        let cardinality = self.state.objects().cardinality.read();
        SNAPSHOT_ENTRIES.with(|count| count.set(count.get().saturating_add(cardinality.len())));
        cardinality.clone()
    }

    /// Entries cloned into cardinality snapshots on the current worker.
    #[doc(hidden)]
    #[must_use]
    pub fn cardinality_snapshot_entries_for_diagnostics() -> usize {
        SNAPSHOT_ENTRIES.with(std::cell::Cell::get)
    }

    /// Reads every relation's statistics in place, without copying them.
    pub fn read_cardinality_stats<T>(
        &self,
        read: impl FnOnce(&HashMap<String, CollectionCardinalityStats>) -> T,
    ) -> T {
        read(&self.state.objects().cardinality.read())
    }

    pub fn set_cardinality_stats(&self, collection: &str, stats: CollectionCardinalityStats) {
        self.state
            .objects()
            .cardinality
            .write()
            .insert(collection.to_string(), stats);
        self.bump_maintenance_version();
    }

    pub fn clear_cardinality_stats(&self, collection: &str) {
        let mut cardinality = self.state.objects().cardinality.write();
        if let Some(key) = stored_key(&cardinality, collection) {
            cardinality.remove(&key);
        }
        self.bump_maintenance_version();
    }

    /// Moves a known row count by a committed write's row delta. A relation
    /// without a hint keeps none: only a rebuild establishes a base count.
    pub fn adjust_row_cardinality(&self, collection: &str, delta: i64) {
        self.adjust_committed_row_cardinality(collection, None, delta);
    }

    /// Applies a receipt only when its rows were absent from the exact scan.
    #[doc(hidden)]
    pub fn adjust_committed_row_cardinality(
        &self,
        collection: &str,
        generation: Option<u64>,
        delta: i64,
    ) {
        if delta == 0 {
            return;
        }
        let mut cardinality = self.state.objects().cardinality.write();
        let stored = stored_key(&cardinality, collection);
        let Some(stats) = stored.and_then(|name| cardinality.get_mut(&name)) else {
            return;
        };
        if apply_receipt(stats, generation, delta) {
            self.bump_maintenance_version();
        }
    }

    /// Accounts for acknowledged COPY rows and retires outgrown samples.
    #[must_use]
    #[doc(hidden)]
    pub fn account_copy_cardinality(
        &self,
        collection: &str,
        generation: Option<u64>,
        delta: i64,
    ) -> bool {
        let mut cardinality = self.state.objects().cardinality.write();
        let Some(stats) =
            stored_key(&cardinality, collection).and_then(|key| cardinality.get_mut(&key))
        else {
            return true;
        };
        let changed = apply_receipt(stats, generation, delta);
        let refresh = samples_outgrown(stats);
        let retire = refresh && (!stats.fields.is_empty() || !stats.indexes.is_empty());
        if retire {
            stats.fields.clear();
            stats.indexes.clear();
        }
        if changed || retire {
            self.bump_maintenance_version();
        }
        refresh
    }

    /// Checks whether a queued refresh is still useful after a catalog update.
    #[must_use]
    #[doc(hidden)]
    pub fn has_outgrown_statistics(&self, collection: &str) -> bool {
        let cardinality = self.state.objects().cardinality.read();
        stored_key(&cardinality, collection)
            .and_then(|key| cardinality.get(&key))
            .is_none_or(samples_outgrown)
    }

    pub fn set_index_cardinality(&self, collection: &str, key: String, cardinality: u64) {
        let mut cardinality_map = self.state.objects().cardinality.write();
        let stats = cardinality_map
            .entry(collection.to_string())
            .or_insert_with(|| CollectionCardinalityStats {
                hydrated: false,
                ..CollectionCardinalityStats::default()
            });
        stats.set_index_cardinality(key, cardinality);
        self.bump_maintenance_version();
    }

    pub fn remove_index_cardinality(&self, collection: &str, key: &str) {
        let mut cardinality = self.state.objects().cardinality.write();
        if let Some(stats) = stored_key(&cardinality, collection)
            .as_deref()
            .and_then(|name| cardinality.get_mut(name))
        {
            stats.indexes.remove(key);
            self.bump_maintenance_version();
        }
    }

    pub fn hydrate_cardinality_stats(
        &self,
        collection: &str,
        mut stats: CollectionCardinalityStats,
    ) {
        stats.hydrated = true;
        let mut cardinality = self.state.objects().cardinality.write();
        cardinality.retain(|stored, _| !name_matches(collection, stored));
        cardinality.insert(collection.to_string(), stats);
        self.bump_maintenance_version();
    }
}

fn apply_receipt(
    stats: &mut CollectionCardinalityStats,
    generation: Option<u64>,
    delta: i64,
) -> bool {
    if delta == 0
        || stats.hydrated
            && generation.is_some_and(|generation| generation <= stats.built_generation)
    {
        return false;
    }
    stats.apply_row_delta(delta);
    true
}

fn samples_outgrown(stats: &CollectionCardinalityStats) -> bool {
    let sampled = stats
        .fields
        .values()
        .map(|field| field.non_null_count + field.null_count + field.missing_count)
        .max()
        .unwrap_or_default();
    !stats.hydrated || stats.row_count > sampled.saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refs #2701.
    #[test]
    fn should_account_out_of_order_receipts_after_the_exact_count_generation() {
        // Arrange
        let catalog = Catalog::new();
        catalog.hydrate_cardinality_stats(
            "t",
            CollectionCardinalityStats {
                built_generation: 40,
                row_count: 0,
                ..CollectionCardinalityStats::default()
            },
        );

        // Act
        catalog.adjust_committed_row_cardinality("t", Some(42), -1);
        catalog.adjust_committed_row_cardinality("t", Some(40), 25);
        catalog.adjust_committed_row_cardinality("t", Some(41), 1);
        catalog.adjust_committed_row_cardinality("t", Some(43), 2);

        // Assert
        let stats = catalog
            .get_cardinality_stats("t")
            .expect("exact count base");
        assert_eq!(stats.built_generation, 40);
        assert_eq!(stats.row_count, 2);
    }

    /// Refs #2034.
    #[test]
    fn should_count_rows_that_are_written_by_the_full_name_of_a_table() {
        // Arrange
        let catalog = Catalog::new();
        for name in ["t", "other.public.u"] {
            catalog.hydrate_cardinality_stats(name, CollectionCardinalityStats::default());
        }

        // Act
        catalog.adjust_row_cardinality("postgres.public.t", 5);
        catalog.adjust_row_cardinality("postgres.public.u", 7);

        // Assert
        let rows = ["t", "other.public.u"].map(|name| {
            catalog
                .get_cardinality_stats(name)
                .map(|stats| stats.row_count)
        });
        assert_eq!(rows, [Some(5), Some(0)]);
    }
}
