//! Commit a new or refreshed materialized view beside writes to its sources.

use super::{CassieError, ExpectedStorageValue, Midge, StorageMutation, StorageOverlay};
use crate::adapter::{AdapterTransaction, StorageRequestContext, TransactionMode};
use crate::catalog::ProjectionMeta;

impl Midge {
    /// A source write that commits while a view is refreshed marks the stored
    /// record of the view stale. Carries such marks over to the refreshed
    /// record and returns the records that got one. Any other change of the
    /// stored record still conflicts when the transaction commits.
    ///
    /// A new view has no stored record yet, so it is marked when a source has
    /// moved past the generation that the view was built from.
    ///
    /// # Errors
    /// Returns an error if a record cannot be read or decoded.
    #[doc(hidden)]
    pub fn carry_stale_marks_to_staged_views(
        &self,
        database: &str,
        overlay: &mut StorageOverlay,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<ProjectionMeta>, CassieError> {
        let prefix = Self::projection_prefix();
        let mut tx = None;
        let mut marked = Vec::new();
        let records = overlay
            .changes
            .range_mut(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix));
        for (key, change) in records {
            controls.check_interruption()?;
            let Some(staged) = &change.value else {
                continue;
            };
            if matches!(change.expected, ExpectedStorageValue::Untracked) {
                continue;
            }
            let tx = match &mut tx {
                Some(tx) => tx,
                slot => slot.insert(
                    self.begin_raw_database_adapter_tx(database, TransactionMode::ReadOnly)?,
                ),
            };
            if !overlay.built_views.is_empty() {
                let _memory = controls.reserve_query_memory(staged.len().saturating_mul(2))?;
                let mut record: ProjectionMeta = serde_json::from_slice(staged)?;
                let mark = record
                    .versions
                    .first()
                    .and_then(|version| overlay.built_views.get(&version.created_ms));
                if let Some(mark) = mark {
                    // Also when it replaces a dropped view of the same name,
                    // whose stale marks say nothing about the new sources.
                    let writes = self.source_writes_since_build(tx, &record, *mark)?;
                    if writes != 0 {
                        record.mark_stale(writes);
                        change.value = Some(serde_json::to_vec(&record)?);
                        marked.push(record);
                    }
                    continue;
                }
            }
            let ExpectedStorageValue::Present(before) = &change.expected else {
                // Renamed: the record carries its own stale marks.
                continue;
            };
            let Some(latest) = tx.get(key).map_err(CassieError::from)? else {
                continue;
            };
            if latest[..] == before[..] {
                continue;
            }
            // The decoded records live only for this step.
            let _memory = controls.reserve_query_memory(
                before
                    .len()
                    .saturating_add(staged.len())
                    .saturating_add(latest.len())
                    .saturating_mul(2),
            )?;
            if let Some(record) = with_stale_marks(before, staged, &latest)? {
                *change = StorageMutation {
                    value: Some(serde_json::to_vec(&record)?),
                    ttl_seconds: change.ttl_seconds,
                    expected: ExpectedStorageValue::Present(latest.to_vec()),
                };
                marked.push(record);
            }
        }
        Ok(marked)
    }

    /// How many times the sources of a materialized view were written since
    /// its rows were read.
    fn source_writes_since_build(
        &self,
        tx: &AdapterTransaction,
        view: &ProjectionMeta,
        truncation_mark: u64,
    ) -> Result<u64, CassieError> {
        if !view.is_sql_materialized_view() {
            return Ok(0);
        }
        let sources = view
            .versions
            .iter()
            .filter(|version| Some(&version.version_id) == view.active_version.as_ref())
            .filter_map(|version| version.source_generations.as_ref())
            .flatten();
        let mut writes = 0_u64;
        for (source, built) in sources {
            let current = Self::load_collection_generation_from_tx(tx, source)?;
            writes = writes
                .saturating_add(current.saturating_sub(built.generation))
                .saturating_add(u64::from(
                    self.truncated_since(built.relation_id, truncation_mark),
                ));
        }
        Ok(writes)
    }
}

/// The staged record with the stale marks that lead from `before` to
/// `latest`, or `None` when something else changed as well.
fn with_stale_marks(
    before: &[u8],
    staged: &[u8],
    latest: &[u8],
) -> Result<Option<ProjectionMeta>, CassieError> {
    let mut before: ProjectionMeta = serde_json::from_slice(before)?;
    let mut staged: ProjectionMeta = serde_json::from_slice(staged)?;
    if !before.is_sql_materialized_view() || !staged.is_sql_materialized_view() {
        return Ok(None);
    }
    let writes = serde_json::from_slice::<ProjectionMeta>(latest)?
        .lag
        .saturating_sub(before.lag);
    before.mark_stale(writes);
    if writes == 0 || serde_json::to_vec(&before)? != latest {
        return Ok(None);
    }
    staged.mark_stale(writes);
    Ok(Some(staged))
}
