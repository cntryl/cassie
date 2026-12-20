#[path = "null_safe_checks.rs"]
mod null_safe_checks;
use super::vector_helpers::project_payload_fields;
use super::{
    BTreeMap, Cassie, CassieSession, DocumentRef, FieldConstraint, Instant, MidgeScanTimings,
    RowDecode, RowFilter, TransactionRowChange, Uuid,
};
use cassie_runtime::CassieError;

mod canonical_values;
#[cfg(test)]
pub(crate) mod commit_window_pause;
mod controlled;
mod payload_keys;
#[path = "documents/validation.rs"]
mod validation;

#[cfg(test)]
mod validation_tests;

impl Cassie {
    pub(crate) fn write_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: Option<String>,
        payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<String, CassieError> {
        self.write_document_for_session_with_cancellation(
            session,
            collection,
            controlled::DocumentWriteRequest::new(id, payload, apply_defaults, exclude_id),
        )
    }

    fn write_document_for_session_with_cancellation(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        request: controlled::DocumentWriteRequest<'_>,
    ) -> Result<String, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            request.cancellation,
        );
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
        }
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            self.write_document_for_session_with_held_collection_gates(session, collection, request)
        })
    }

    fn write_document_for_session_with_held_collection_gates(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        request: controlled::DocumentWriteRequest<'_>,
    ) -> Result<String, CassieError> {
        let controlled::DocumentWriteRequest {
            id,
            payload,
            apply_defaults,
            exclude_id,
            cancellation,
        } = request;
        let payload = self.prepare_document_write_for_session(
            session,
            collection,
            payload,
            apply_defaults,
            exclude_id,
        )?;
        controlled::check_document_cancellation(cancellation)?;

        if let Some(session) = session {
            if session.is_transaction_active() {
                // Time-ordered identities keep scans in insertion order.
                let id = id.unwrap_or_else(|| Uuid::now_v7().to_string());
                session.stage_document_write(collection, id.clone(), payload)?;
                return Ok(id);
            }
        }

        let options = self.document_write_options(collection);
        let (row_id, stats, row_delta) = self
            .midge
            .put_document_with_stats_and_options(collection, id, payload, &options)?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        #[cfg(test)]
        commit_window_pause::reach();
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(row_id)
    }

    /// Validate defaulted candidates without consulting uncommitted unique owners.
    pub(crate) fn prepare_upsert_candidate(
        &self,
        collection: &str,
        mut payload: serde_json::Value,
    ) -> Result<serde_json::Value, CassieError> {
        let schema = self
            .catalog
            .get_schema(collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;
        let constraints = self.catalog.get_constraints(collection);
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);
        Self::validate_payload_schema(collection, &schema, &payload)?;
        self.validate_domain_columns(None, collection, &schema, &payload, None)?;
        self.validate_row_constraints(collection, &payload, &constraints)?;
        Ok(payload)
    }

    pub(crate) fn prepare_document_write_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<serde_json::Value, CassieError> {
        let (payload, constraints) = self.prepare_document_write_deferring_foreign_keys(
            session,
            collection,
            payload,
            apply_defaults,
            exclude_id,
        )?;
        self.validate_foreign_keys_for_session(session, collection, &payload, &constraints)?;
        Ok(payload)
    }

    /// Prepares a document write without checking FOREIGN KEY references.
    ///
    /// Returns the collection constraints so the caller can check references,
    /// for example once per distinct parent key across a batch of rows.
    pub(crate) fn prepare_document_write_deferring_foreign_keys(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        mut payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<(serde_json::Value, Vec<FieldConstraint>), CassieError> {
        let schema = self
            .catalog
            .get_schema(collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;

        let constraints = self.catalog.get_constraints(collection);
        if apply_defaults && !constraints.is_empty() {
            super::defaults::apply_default_values(self, session, &mut payload, &constraints)?;
        }
        if apply_defaults {
            self.apply_domain_defaults(collection, &mut payload)?;
        }
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);

        Self::validate_payload_schema(collection, &schema, &payload)?;
        self.validate_domain_columns(session, collection, &schema, &payload, exclude_id)?;

        let indexes = self.catalog.list_vector_indexes(collection);
        if !indexes.is_empty() {
            self.apply_vector_indexes(collection, &mut payload, indexes.as_slice())?;
        }

        self.validate_constraints_for_session(
            session,
            collection,
            &payload,
            &constraints,
            exclude_id,
        )?;
        self.validate_unique_indexes_for_session(session, collection, &payload, exclude_id, None)?;

        Ok((payload, constraints))
    }

    pub(crate) fn put_prepared_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: String,
        payload: serde_json::Value,
    ) -> Result<String, CassieError> {
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
            if session.is_transaction_active() {
                session.stage_document_write(collection, id.clone(), payload)?;
                return Ok(id);
            }
        }

        let options = self.document_write_options(collection);
        let (row_id, stats, row_delta) = self.midge.put_document_with_stats_and_options(
            collection,
            Some(id),
            payload,
            &options,
        )?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(row_id)
    }

    pub(crate) fn delete_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
    ) -> Result<bool, CassieError> {
        self.delete_document_for_session_with_cancellation(session, collection, id, None)
    }

    fn delete_document_for_session_with_cancellation(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
        cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ) -> Result<bool, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            cancellation,
        );
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            self.delete_document_for_session_with_held_collection_gates(
                session,
                collection,
                id,
                cancellation,
            )
        })
    }

    #[doc(hidden)]
    pub fn delete_document_with_referential_actions(
        &self,
        collection: &str,
        id: &str,
        cancellation: &cassie_runtime::controls::QueryCancellationHandle,
    ) -> Result<bool, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            Some(cancellation),
        );
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            controlled::check_document_cancellation(Some(cancellation))?;
            let Some(document) = self.get_document_for_session(None, collection, id)? else {
                return Ok(false);
            };
            crate::executor::delete_document_with_referential_actions(
                self,
                collection,
                id,
                &document.payload,
                cancellation.clone(),
            )
        })
    }

    fn delete_document_for_session_with_held_collection_gates(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
        cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ) -> Result<bool, CassieError> {
        controlled::check_document_cancellation(cancellation)?;
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
            if session.is_transaction_active() {
                let existed = self
                    .get_document_for_session(Some(session), collection, id)?
                    .is_some();
                session.stage_document_delete(collection, id.to_string())?;
                return Ok(existed);
            }
        }

        let options = self.document_write_options(collection);
        let (removed, stats, row_delta) = self
            .midge
            .delete_document_with_stats_and_options(collection, id, &options)?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(removed)
    }

    fn refresh_runtime_data_epoch(&self) -> Result<(), CassieError> {
        self.runtime.set_data_epoch(self.midge.data_epoch()?);
        Ok(())
    }

    pub(crate) fn get_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
    ) -> Result<Option<DocumentRef>, CassieError> {
        if let Some(session) = session {
            if let Some(change) = session.read_document_change(collection, id) {
                return Ok(match change {
                    TransactionRowChange::Upsert(payload) => Some(DocumentRef {
                        id: id.to_string(),
                        payload,
                    }),
                    TransactionRowChange::Delete => None,
                });
            }
        }

        Ok(self.midge.get_document(collection, id)?)
    }

    pub(crate) fn scan_projected_documents_batched_for_session_with_filter_and_timings(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        batch_size: usize,
        fields: &[String],
        filter: Option<&RowFilter>,
        limit: Option<usize>,
    ) -> Result<(Vec<Vec<DocumentRef>>, MidgeScanTimings), CassieError> {
        let started = Instant::now();
        let mut timings = MidgeScanTimings::default();
        let collection_changes = session.map(|session| session.staged_write_snapshot(collection));
        if collection_changes
            .as_ref()
            .is_none_or(super::session::StagedWriteSnapshot::is_empty)
        {
            let (batches, scan_timings) = self
                .midge
                .scan_projected_rows_batched_filter_limit_with_timings(
                    collection,
                    batch_size,
                    fields.to_vec(),
                    filter,
                    limit,
                )?;
            let measured = scan_timings.scan.saturating_add(scan_timings.row_decode);
            timings = scan_timings;
            timings.scan = timings
                .scan
                .saturating_add(started.elapsed().saturating_sub(measured));
            return Ok((batches, timings));
        }

        let mut rows = self
            .midge
            .scan_rows_for_rebuild(collection, RowDecode::ProjectedHistorical(fields.to_vec()))?
            .into_iter()
            .map(|document| (document.id.clone(), document))
            .collect::<BTreeMap<_, _>>();

        let collection_changes = collection_changes.expect("nonempty staged snapshot selected");
        for (id, change) in collection_changes.ordered_changes() {
            match change {
                TransactionRowChange::Upsert(payload) => {
                    rows.insert(
                        id.clone(),
                        DocumentRef {
                            id: id.clone(),
                            payload: project_payload_fields(payload, fields),
                        },
                    );
                }
                TransactionRowChange::Delete => {
                    rows.remove(id);
                }
            }
        }

        let batch_size = batch_size.max(1);
        let mut batches = Vec::new();
        let mut current = Vec::with_capacity(batch_size);
        for document in rows.into_values() {
            current.push(document);
            if current.len() >= batch_size {
                batches.push(current);
                current = Vec::with_capacity(batch_size);
            }
        }
        if !current.is_empty() {
            batches.push(current);
        }

        let measured = timings.scan.saturating_add(timings.row_decode);
        timings.scan = timings
            .scan
            .saturating_add(started.elapsed().saturating_sub(measured));

        Ok((batches, timings))
    }

    pub(crate) fn find_document_id_by_fields(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        values: &[(&str, &serde_json::Value)],
        exclude_id: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        for document in self
            .scan_documents_batched_for_session(session, collection, 1024)?
            .into_iter()
            .flatten()
        {
            if exclude_id.is_some_and(|id| document.id == id) {
                continue;
            }

            if values
                .iter()
                .all(|(field, value)| document.payload.get(*field) == Some(*value))
            {
                return Ok(Some(document.id));
            }
        }

        Ok(None)
    }

    pub(crate) fn refresh_projection_metadata(&self, collection: &str) -> Result<(), CassieError> {
        if let Some(metadata) = self.midge.projection_metadata(collection)? {
            self.catalog
                .refresh_collection_projection_metadata(metadata);
        }
        Ok(())
    }
}
