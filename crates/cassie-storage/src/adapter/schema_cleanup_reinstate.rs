//! Restore or replace an index that a private transactional cleanup drops.

use super::{
    guard_decode, CassieError, IndexKind, Midge, PendingSchemaCleanup, PendingSchemaCleanupAction,
};
use crate::adapter::IndexMeta;

impl Midge {
    /// Reinstates an unchanged nonunique scalar index dropped in this DDL
    /// overlay. With the original definition and identity intact, the normal
    /// index build can refresh its entries without retiring a physical owner.
    ///
    /// # Errors
    /// Returns an error for a conflicting durable cleanup or failed storage access.
    pub fn reinstate_staged_scalar_index(
        &self,
        requested: &IndexMeta,
    ) -> Result<Option<IndexMeta>, CassieError> {
        if !self.has_staged_transactional_ddl_scope()
            || requested.kind != IndexKind::Scalar
            || requested.unique
        {
            return Ok(None);
        }
        let table = &self.canonical_collection_name(&requested.collection);
        let name = &requested.name;
        let gate = self.collection_write_gate(table);
        let _guard = gate.lock();
        let _fresh_reads = crate::adapter::NativeStatementReadScope::enter(None, None);
        let Some(existing) = self.get_index(table, name)? else {
            return Ok(None);
        };
        if existing.collection != *table
            || existing.name != *name
            || !existing.read_definition_matches(requested)
            || existing.storage_id().is_none_or(|id| id == 0)
            || existing.relation_id() != Some(self.index_publication_relation_id(table)?)
        {
            return Ok(None);
        }
        self.ensure_no_persisted_index_cleanup(table, name)?;
        let mut tx = self.begin_data_rw_tx_for(table)?;
        let Some(key) = Self::staged_index_cleanup_key(&tx, table, name)? else {
            return Ok(None);
        };
        tx.delete(key).map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(Some(existing))
    }

    /// Completes the drop of the index `name` that this DDL overlay has staged, so
    /// that a constraint of the same statement or transaction can build another
    /// index with that name. COMMIT publishes the removal of the old entries and
    /// the new index together. Before it, storage keeps the original index, so
    /// recovery after a crash has nothing to complete.
    ///
    /// # Errors
    /// Returns an error for a conflicting durable cleanup or failed storage access.
    pub fn release_staged_index_name(&self, table: &str, name: &str) -> Result<(), CassieError> {
        if !self.has_staged_transactional_ddl_scope() {
            return Ok(());
        }
        let table = &self.canonical_collection_name(table);
        let gate = self.collection_write_gate(table);
        let _guard = gate.lock();
        let _fresh_reads = crate::adapter::NativeStatementReadScope::enter(None, None);
        let tx = self.begin_data_readonly_tx_for(table)?;
        let Some(key) = Self::staged_index_cleanup_key(&tx, table, name)? else {
            return Ok(());
        };
        drop(tx);
        self.ensure_no_persisted_index_cleanup(table, name)?;
        self.complete_drop_index_cleanup(table, name)?;
        let mut tx = self.begin_data_rw_tx_for(table)?;
        tx.delete(key).map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// The key of the only cleanup record for the index `name` of `table`.
    fn staged_index_cleanup_key(
        tx: &crate::adapter::AdapterTransaction,
        table: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, CassieError> {
        let controls = crate::adapter::NativePublicationControlScope::current_request_controls();
        let request = controls
            .as_ref()
            .map(crate::adapter::NativeRequestControls::context);
        let mut marker_key = None;
        for entry in tx
            .scan(&crate::adapter::Query::new().prefix(Self::schema_cleanup_prefix().into()))
            .map_err(CassieError::from)?
        {
            if let Some(controls) = request.as_ref() {
                controls.check_interruption()?;
            }
            let (key, raw) = entry.map_err(CassieError::from)?;
            let marker = guard_decode::decode::<PendingSchemaCleanup>(
                &raw,
                request.as_ref(),
                "pending schema cleanup",
            )?;
            if let PendingSchemaCleanupAction::Index {
                table: owner,
                index,
            } = &marker.value.action
            {
                if owner == table && index == name {
                    if marker_key.is_some()
                        || key[..] != Self::schema_cleanup_key(table, &marker.value.cleanup_id)
                    {
                        return Ok(None);
                    }
                    marker_key = Some(key.to_vec());
                }
            }
        }
        Ok(marker_key)
    }
}
