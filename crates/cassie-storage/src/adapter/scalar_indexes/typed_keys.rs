//! Index and uniqueness keys of columns that store typed text, such as
//! `timestamptz`, `interval` and `inet`.
//!
//! Layouts before v8 keyed a literal of these types as the statement spelled
//! it. `2026-01-05Z` and `2026-01-05 00:00:00+00` are one instant and one stored
//! row value, but had two keys, so a lookup missed the row. The stored row does
//! not tell how it was spelled, so the upgrade rebuilds the indexes.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use cassie_core::types::extended::index_key::was_keyed_as_written;

use super::domain_keys::{equal_values_conflict, Entries};
use super::{
    CassieError, IndexMeta, Midge, RowSchema, SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE,
    SCALAR_INDEX_FLUSH_INTERVAL_BATCHES,
};
use crate::adapter::transactions::AdapterMutationError;
use crate::adapter::{AdapterTransaction, Query};

pub(super) fn keys_typed_text(row_schema: &RowSchema, column: &str) -> bool {
    row_schema
        .active_field(column)
        .is_some_and(|field| was_keyed_as_written(&field.data_type))
}

/// Whether a key or a covered value of `index` can hold typed text. An
/// expression or a predicate can read any column.
fn holds_typed_text(index: &IndexMeta, row_schema: &RowSchema) -> bool {
    if index.expressions.is_empty() && index.predicate.is_none() {
        let mut columns = index
            .normalized_fields()
            .into_iter()
            .chain(index.normalized_include_fields());
        return columns.any(|column| keys_typed_text(row_schema, &column));
    }
    row_schema
        .fields
        .iter()
        .any(|field| !field.retired && was_keyed_as_written(&field.data_type))
}

impl Midge {
    /// Notes whether the opened store has keys that a layout before v8 wrote,
    /// and refuses values that keep them from being upgraded. Call this before
    /// anything can raise the layout, such as finishing an interrupted schema
    /// change, so that the previous version still opens a refused store.
    ///
    /// # Errors
    ///
    /// Returns an error when a unique column holds two spellings of one value,
    /// or the layout cannot be read.
    pub fn check_typed_index_keys(&self) -> Result<(), CassieError> {
        let current = Self::keys_typed_text_as_stored(self.storage_layout_version()?);
        self.typed_keys_outdated.store(!current, Ordering::Release);
        if current {
            return Ok(());
        }
        let databases = self.database_names();
        let numbers = if self.has_domain_index_key_layout()? {
            Ok(Vec::new())
        } else {
            self.check_number_domain_keys(&databases)
        };
        match numbers.and_then(|_| self.check_typed_text_keys(&databases)) {
            Err(conflict @ CassieError::StorageBootstrap(_)) => Err(conflict),
            // An interrupted schema change can keep a table from being read
            // until recovery finishes it. The upgrade itself checks again.
            Ok(_) | Err(_) => Ok(()),
        }
    }

    /// Rebuilds the keys that layouts before v8 made from typed text as it was
    /// written, if [`Self::check_typed_index_keys`] found any.
    ///
    /// The layout is raised to v8 last, so an interrupted upgrade starts again.
    ///
    /// # Errors
    ///
    /// Returns an error when a unique column holds two spellings of one value,
    /// before anything changes, or when storage cannot be read or written.
    pub fn upgrade_typed_index_keys(&self) -> Result<(), CassieError> {
        if !self.typed_keys_outdated.load(Ordering::Acquire) {
            return Ok(());
        }
        let holds_typed_keys = self.rekey_typed_text(&self.database_names())?;
        self.typed_keys_outdated.store(false, Ordering::Release);
        if holds_typed_keys {
            self.require_typed_index_key_layout()?;
        }
        Ok(())
    }

    /// Finds the tables with an index or unique constraint that holds typed
    /// text, and refuses equal values in a unique column. Nothing changes.
    ///
    /// # Errors
    ///
    /// Returns the constraint that equal values violate, or a storage error.
    pub(super) fn check_typed_text_keys(
        &self,
        databases: &[String],
    ) -> Result<Vec<(String, RowSchema)>, CassieError> {
        let indexes = self.list_indexes()?;
        let mut affected = Vec::new();
        for database in databases {
            let tx = self.begin_database_readonly_tx(database)?;
            for collection in Self::load_collections(&tx)? {
                let row_schema = self.row_schema(&collection)?;
                let keyed = indexes.iter().any(|index| {
                    index.collection == collection
                        && Self::scalar_index_supports_storage(index)
                        && holds_typed_text(index, &row_schema)
                });
                if keyed || self.has_unique_typed_text(&collection, &row_schema)? {
                    affected.push((collection, row_schema));
                }
            }
        }
        for (collection, row_schema) in &affected {
            self.typed_index_entries(collection, row_schema)?;
        }
        Ok(affected)
    }

    /// Returns whether any index or unique constraint holds typed text.
    pub(super) fn rekey_typed_text(&self, databases: &[String]) -> Result<bool, CassieError> {
        // Report every conflict before any table changes.
        let affected = self.check_typed_text_keys(databases)?;
        if !affected.is_empty() {
            self.require_typed_index_key_rebuild()?;
        }
        for (collection, row_schema) in &affected {
            self.with_collection_write_gates(std::slice::from_ref(collection), || {
                self.rebuild_typed_index_keys(collection, row_schema)
            })?;
        }
        Ok(!affected.is_empty())
    }

    fn has_unique_typed_text(
        &self,
        collection: &str,
        row_schema: &RowSchema,
    ) -> Result<bool, CassieError> {
        let constraints = self.load_constraints(collection)?;
        Ok(constraints.iter().any(|constraint| {
            keys_typed_text(row_schema, &constraint.field)
                && crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
        }))
    }

    fn typed_index_entries(
        &self,
        collection: &str,
        row_schema: &RowSchema,
    ) -> Result<(Vec<Vec<u8>>, Entries), CassieError> {
        self.rebuilt_index_entries(collection, row_schema, was_keyed_as_written, |index| {
            holds_typed_text(index, row_schema)
        })
        .map_err(|error| {
            equal_values_conflict(
                error,
                "equal values written differently, as 24 hours and 1 day are",
            )
        })
    }

    /// Writes the new keys before it deletes the ones they replace, so that an
    /// interrupted rebuild hides no row that an index named before.
    fn rebuild_typed_index_keys(
        &self,
        collection: &str,
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        let (prefixes, entries) = self.typed_index_entries(collection, row_schema)?;
        self.commit_in_batches(collection, &entries, |tx, (key, value)| {
            tx.put(key.clone(), value.clone(), None)
        })?;
        let current = entries
            .iter()
            .map(|(key, _)| &**key)
            .collect::<HashSet<_>>();
        for prefix in prefixes {
            let replaced = self.other_keys(collection, prefix, &current)?;
            self.commit_in_batches(collection, &replaced, |tx, key| tx.delete(key.clone()))?;
        }
        Ok(())
    }

    fn other_keys(
        &self,
        collection: &str,
        prefix: Vec<u8>,
        current: &HashSet<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let mut other = Vec::new();
        for entry in tx
            .scan(&Query::new().prefix(prefix.into()))
            .map_err(CassieError::from)?
        {
            let (key, _) = entry.map_err(CassieError::from)?;
            if !current.contains(&*key) {
                other.push(key.to_vec());
            }
        }
        Ok(other)
    }

    /// A large table takes more than one transaction, because Midge bounds what
    /// one may hold and what may wait for a flush.
    fn commit_in_batches<T>(
        &self,
        collection: &str,
        items: &[T],
        stage: impl Fn(&mut AdapterTransaction, &T) -> Result<(), AdapterMutationError>,
    ) -> Result<(), CassieError> {
        for (batch, items) in items
            .chunks(SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE)
            .enumerate()
        {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            for item in items {
                stage(&mut tx, item).map_err(CassieError::from)?;
            }
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)?;
            if (batch + 1) % SCALAR_INDEX_FLUSH_INTERVAL_BATCHES == 0 {
                self.flush_data_family_for_collection(collection)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "typed_keys_tests.rs"]
mod tests;
