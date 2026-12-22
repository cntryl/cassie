use std::collections::HashMap;

use super::Catalog;
use crate::catalog::name_matches;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;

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
        self.state.objects().cardinality.read().clone()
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
        if cardinality.remove(collection).is_none() {
            let matching_key = cardinality
                .keys()
                .find(|stored| name_matches(stored, collection))
                .cloned();
            if let Some(key) = matching_key {
                cardinality.remove(&key);
            }
        }
        self.bump_maintenance_version();
    }

    /// Moves a known row count by a committed write's row delta. A relation
    /// without a hint keeps none: only a rebuild establishes a base count.
    pub fn adjust_row_cardinality(&self, collection: &str, delta: i64) {
        if delta == 0 {
            return;
        }
        let mut cardinality = self.state.objects().cardinality.write();
        let stored = if cardinality.contains_key(collection) {
            Some(collection.to_string())
        } else {
            cardinality
                .keys()
                .find(|stored| name_matches(stored, collection))
                .cloned()
        };
        let Some(stats) = stored.and_then(|name| cardinality.get_mut(&name)) else {
            return;
        };
        if delta.is_positive() {
            stats.row_count = stats.row_count.saturating_add(delta.unsigned_abs());
        } else if delta.is_negative() {
            stats.row_count = stats.row_count.saturating_sub(delta.unsigned_abs());
        }
        self.bump_maintenance_version();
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
        let stored_key = if cardinality.contains_key(collection) {
            Some(collection.to_string())
        } else {
            cardinality
                .keys()
                .find(|stored| name_matches(stored, collection))
                .cloned()
        };
        if let Some(stats) = stored_key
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
