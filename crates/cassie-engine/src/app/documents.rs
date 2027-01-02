#[path = "null_safe_checks.rs"]
pub(super) mod null_safe_checks;
use super::vector_helpers::project_payload_fields;
use super::{
    BTreeMap, Cassie, CassieSession, DocumentRef, FieldConstraint, Instant, MidgeScanTimings,
    RowDecode, RowFilter, TransactionRowChange, Uuid,
};
use cassie_runtime::CassieError;
use std::sync::Arc;

mod canonical_values;
#[cfg(test)]
pub(crate) mod commit_window_pause;
mod controlled;
mod payload_keys;
mod replay_rows;
mod session_rows;
#[cfg(test)]
mod session_rows_tests;
#[path = "documents/validation.rs"]
mod validation;

#[cfg(test)]
mod validation_tests;

#[derive(Debug)]
pub(super) struct WriteDefinition {
    pub(super) schema: Option<cassie_catalog::CollectionSchema>,
    pub(super) constraints: Arc<[FieldConstraint]>,
    indexes: Vec<super::VectorIndexRecord>,
}

impl WriteDefinition {
    pub(super) fn read(catalog: &crate::catalog::Catalog, collection: &str) -> Self {
        Self {
            schema: catalog.get_schema(collection),
            constraints: catalog.get_constraints(collection).into(),
            indexes: catalog.list_vector_indexes(collection),
        }
    }

    fn schema(&self, collection: &str) -> Result<&cassie_catalog::CollectionSchema, CassieError> {
        self.schema
            .as_ref()
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_owned()))
    }
}

impl Cassie {
    pub(super) fn write_definition(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
    ) -> Arc<WriteDefinition> {
        session.map_or_else(
            || Arc::new(WriteDefinition::read(&self.catalog, collection)),
            |session| session.write_definition_of_statement(&self.catalog, collection),
        )
    }

    /// Writes a new row. An `INSERT ... ON CONFLICT` only proposes it: COMMIT
    /// can still resolve it against a row that was committed in the meantime.
    pub(crate) fn write_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: Option<String>,
        payload: serde_json::Value,
        apply_defaults: bool,
        is_proposal: bool,
    ) -> Result<String, CassieError> {
        let mut request = controlled::DocumentWriteRequest::new(id, payload, apply_defaults, None);
        request.is_proposal = is_proposal;
        self.write_document_for_session_with_cancellation(session, collection, request)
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
        let requests = super::embedding_requests::EmbeddingRequests::for_write(self, collection);
        let Some(requests) = requests else {
            return self.with_row_write_gates(collection, || {
                self.write_document_for_session_with_held_collection_gates(
                    session, collection, request,
                )
            });
        };
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        loop {
            let result = self.with_row_write_gates(collection, || {
                self.write_document_for_session_with_held_collection_gates(
                    session,
                    collection,
                    request.clone(),
                )
            });
            if result.is_ok() || !requests.request_missing(self, controls.as_ref())? {
                return result;
            }
        }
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
            is_proposal,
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
                if is_proposal {
                    session.stage_proposed_row(collection, id.clone(), &payload)?;
                } else {
                    session.stage_document_write(collection, id.clone(), &payload)?;
                }
                return Ok(id);
            }
        }

        super::embedding_requests::ensure_embeddings_are_ready()?;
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

    /// Gives the columns of `payload` the names and the form in which they are
    /// stored.
    pub(super) fn canonicalize_document(
        collection: &str,
        schema: &cassie_catalog::CollectionSchema,
        payload: &mut serde_json::Value,
    ) -> Result<(), CassieError> {
        payload_keys::normalize_payload_keys(collection, &schema.fields, payload)?;
        canonical_values::canonicalize_typed_values(&schema.fields, payload);
        Ok(())
    }

    /// Validate defaulted candidates without consulting uncommitted unique owners.
    pub(crate) fn prepare_upsert_candidate(
        &self,
        session: &CassieSession,
        collection: &str,
        mut payload: serde_json::Value,
    ) -> Result<serde_json::Value, CassieError> {
        let definition = self.write_definition(Some(session), collection);
        let schema = definition.schema(collection)?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;
        let constraints = &definition.constraints;
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);
        Self::fill_generated_columns(schema, constraints, &mut payload)?;
        Self::validate_payload_schema(collection, schema, &payload)?;
        self.validate_domain_columns(None, collection, schema, &payload, None)?;
        Self::validate_row_constraints_in(Some(schema), collection, &payload, constraints)?;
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
        if !session.is_some_and(|session| session.defer_foreign_keys) {
            let row = (exclude_id, &payload);
            self.validate_foreign_keys_for_session(session, collection, row, &constraints)?;
        }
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
    ) -> Result<(serde_json::Value, Arc<[FieldConstraint]>), CassieError> {
        let definition = self.write_definition(session, collection);
        let schema = definition.schema(collection)?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;

        let constraints = &definition.constraints;
        if apply_defaults && !constraints.is_empty() {
            super::defaults::apply_default_values(
                self,
                session,
                collection,
                &mut payload,
                constraints,
            )?;
        }
        if apply_defaults {
            self.apply_domain_defaults_in(schema, &mut payload, session)?;
        }
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);
        Self::fill_generated_columns(schema, constraints, &mut payload)?;

        Self::validate_payload_schema(collection, schema, &payload)?;
        self.validate_domain_columns(session, collection, schema, &payload, exclude_id)?;

        if !definition.indexes.is_empty() {
            self.apply_vector_indexes(collection, &mut payload, &definition.indexes)?;
        }

        Self::validate_row_constraints_in(Some(schema), collection, &payload, constraints)?;
        self.validate_unique_rules(session, collection, &payload, exclude_id)?;

        Ok((payload, Arc::clone(constraints)))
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
                let definition = self.write_definition(Some(session), collection);
                Self::validate_row_constraints_in(
                    definition.schema.as_ref(),
                    collection,
                    &payload,
                    &definition.constraints,
                )?;
                self.validate_unique_rules(Some(session), collection, &payload, Some(&id))?;
                session.stage_document_write(collection, id.clone(), &payload)?;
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
        self.with_row_write_gates(collection, || {
            self.delete_document_for_session_with_held_collection_gates(
                session,
                collection,
                id,
                cancellation,
            )
        })
    }

    /// Deletes one document with its referential actions, after the transactions
    /// that own the row have ended.
    ///
    /// # Errors
    ///
    /// Returns an error when the wait times out or is canceled, or when a
    /// referential action or storage fails.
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
        loop {
            // A row owner needs the gates to commit, so the wait comes first.
            let claim = self.claim_unsessioned_rows(collection, || {
                std::collections::BTreeSet::from([id.to_owned()])
            })?;
            let deleted = self.with_row_write_gates(collection, || {
                controlled::check_document_cancellation(Some(cancellation))?;
                if self.needs_row_claim(claim.as_ref()) {
                    return Ok(None);
                }
                let Some(document) = self.get_document_for_session(None, collection, id)? else {
                    return Ok(Some(false));
                };
                crate::executor::delete_document_with_referential_actions(
                    self,
                    collection,
                    id,
                    &document.payload,
                    cancellation.clone(),
                )
                .map(Some)
            })?;
            if let Some(deleted) = deleted {
                return Ok(deleted);
            }
        }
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
                        payload: payload.unpack().into_owned(),
                    }),
                    TransactionRowChange::Delete => None,
                });
            }
        }

        let mut document = self.midge.get_document(collection, id)?;
        if let Some(row) = document.as_mut() {
            self.restore_retained_defaults_for(session, collection, row)?;
        }
        Ok(document)
    }

    fn restore_retained_defaults_for(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        row: &mut DocumentRef,
    ) -> Result<(), CassieError> {
        if session.is_some_and(|session| session.transaction_catalog_snapshot().is_some()) {
            self.restore_retained_defaults(collection, row)?;
        }
        Ok(())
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
        for (id, change) in collection_changes.ordered_changes().iter() {
            match change {
                TransactionRowChange::Upsert(payload) => {
                    rows.insert(
                        id.clone(),
                        DocumentRef {
                            id: id.clone(),
                            payload: project_payload_fields(&payload.unpack(), fields),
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

    pub(crate) fn refresh_projection_metadata(&self, collection: &str) -> Result<(), CassieError> {
        if let Some(metadata) = self.midge.projection_metadata(collection)? {
            self.catalog
                .refresh_collection_projection_metadata(metadata);
        }
        Ok(())
    }
}
