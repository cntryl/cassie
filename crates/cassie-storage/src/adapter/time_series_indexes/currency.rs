//! Which time-series manifests a write, a schema change or startup may move on.

use super::{key_encoding, metadata, CassieError, IndexMeta, Midge, TimeSeriesManifest};
use crate::adapter::{AdapterTransaction, RawStorageEntry, StorageRequestContext, UnrepairedIndex};

impl Midge {
    /// The manifest to maintain in a write that raises the table to
    /// `generation`. An index that missed a generation has none: it stays
    /// unused until it is rebuilt.
    pub(super) fn maintained_time_series_manifest_in_tx(
        tx: &AdapterTransaction,
        index: &IndexMeta,
        generation: u64,
    ) -> Result<Option<(Vec<u8>, TimeSeriesManifest)>, CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let key = key_encoding::time_series_index_manifest_key(relation_id, index_id);
        let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(Some((key, TimeSeriesManifest::empty(generation))));
        };
        let manifest = metadata::decode_manifest(&raw)?;
        if manifest.version != metadata::FORMAT_VERSION {
            return Err(CassieError::Parse(format!(
                "unsupported time-series manifest version {}",
                manifest.version
            )));
        }
        let current = manifest.generation == generation
            || manifest.generation.checked_add(1) == Some(generation);
        Ok(current.then_some((key, manifest)))
    }

    /// The write that moves the manifest of `index` from `previous` on to
    /// `next`, when the manifest is current at `previous`.
    pub(in crate::adapter) fn carried_time_series_manifest(
        tx: &AdapterTransaction,
        index: &IndexMeta,
        (previous, next): (u64, u64),
    ) -> Result<Option<RawStorageEntry>, CassieError> {
        let Ok((relation_id, index_id)) = Self::time_series_storage_ids(index) else {
            return Ok(None);
        };
        let key = key_encoding::time_series_index_manifest_key(relation_id, index_id);
        let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        let Ok(mut manifest) = metadata::decode_manifest(&raw) else {
            return Ok(None);
        };
        if manifest.version != metadata::FORMAT_VERSION || manifest.generation != previous {
            return Ok(None);
        }
        manifest.generation = next;
        Ok(Some((key, metadata::encode_manifest(&manifest)?)))
    }

    /// Like [`Self::reconcile_time_series_indexes`], but an index whose check or
    /// repair a memory limit refuses is retired and named instead of failing.
    ///
    /// # Errors
    /// Returns every other error of the reconciliation.
    pub fn reconcile_time_series_indexes_at_startup(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        self.reconcile_or_retire_time_series_indexes(controls, |_| true)
    }

    /// Repairs the `selected` indexes that are behind their rows, and retires
    /// and names those that a memory limit keeps from being repaired.
    pub(super) fn reconcile_or_retire_time_series_indexes(
        &self,
        controls: &StorageRequestContext<'_>,
        selected: impl Fn(&IndexMeta) -> bool,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        let mut unrepaired = Vec::new();
        for index in self
            .list_indexes()?
            .into_iter()
            .filter(|index| Self::time_series_index_supports_storage(index) && selected(index))
        {
            controls.check_interruption()?;
            let index = self.resolved_time_series_index(&index)?;
            let gate = self.collection_write_gate(&index.collection);
            let _guard = gate.lock();
            if let Err(error) = self.repair_time_series_unless_current(&index, controls) {
                let artifact = format!("time_series_repair:{}", index.name);
                let refused = UnrepairedIndex::from_refusal(&index.collection, artifact, error)?;
                // An index that could not be checked may lack entries as well.
                self.retire_time_series_index(&index)?;
                unrepaired.push(refused);
            }
        }
        Ok(unrepaired)
    }

    /// Marks an index that could not be repaired with a generation no table
    /// reaches, so that writes leave it alone and queries read the rows.
    fn retire_time_series_index(&self, index: &IndexMeta) -> Result<(), CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
        tx.put(
            key_encoding::time_series_index_manifest_key(relation_id, index_id),
            metadata::encode_manifest(&TimeSeriesManifest::empty(u64::MAX))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}
