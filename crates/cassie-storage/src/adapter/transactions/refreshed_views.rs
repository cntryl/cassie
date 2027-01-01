//! Commit a refresh of a materialized view beside writes to its sources.

use super::{CassieError, ExpectedStorageValue, Midge, StorageMutation, StorageOverlay};
use crate::adapter::{StorageRequestContext, TransactionMode};
use crate::catalog::ProjectionMeta;

impl Midge {
    /// A source write that commits while a view is refreshed marks the stored
    /// record of the view stale. Carries such marks over to the refreshed
    /// record and returns the records that got one. Any other change of the
    /// stored record still conflicts when the transaction commits.
    ///
    /// # Errors
    /// Returns an error if a record cannot be read or decoded.
    #[doc(hidden)]
    pub fn carry_stale_marks_to_refreshed_views(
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
            let (ExpectedStorageValue::Present(before), Some(staged)) =
                (&change.expected, &change.value)
            else {
                continue;
            };
            let tx = match &mut tx {
                Some(tx) => tx,
                slot => slot.insert(
                    self.begin_raw_database_adapter_tx(database, TransactionMode::ReadOnly)?,
                ),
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
