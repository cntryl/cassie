use crate::embeddings::VectorIndexRecord;

use super::Cassie;
use cassie_runtime::CassieError;

impl Cassie {
    /// Builds a vector index after embedding the rows that predate it.
    ///
    /// Rows whose source column is NULL, and rows that already carry an embedding,
    /// are left as stored. The collection write gates are held across the backfill
    /// and the index build, so no row can be written between them without an
    /// embedding the index would then miss.
    ///
    /// # Errors
    ///
    /// Returns an error when the provider rejects a source value or a write fails.
    #[doc(hidden)]
    pub fn put_vector_index_with_backfill(
        &self,
        index: &VectorIndexRecord,
        sql_index: Option<&crate::catalog::IndexMeta>,
    ) -> Result<(), CassieError> {
        let requests = super::vector_write::requests::EmbeddingRequests::start();
        loop {
            let result = self.build_vector_index_with_backfill(index, sql_index);
            let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
            let again = result.is_err()
                && requests.as_ref().map_or(Ok(false), |requests| {
                    requests.request_missing(self, controls.as_ref())
                })?;
            if !again {
                return result;
            }
        }
    }

    fn build_vector_index_with_backfill(
        &self,
        index: &VectorIndexRecord,
        sql_index: Option<&crate::catalog::IndexMeta>,
    ) -> Result<(), CassieError> {
        let collections = self.referential_write_collections(&index.collection);
        self.midge.with_collection_write_gates(&collections, || {
            if let Some(metadata) = sql_index {
                self.midge
                    .ensure_no_pending_index_cleanup(&index.collection, &metadata.name)
                    .map_err(CassieError::from)?;
            }
            let rows = self.prepare_vector_backfill_with_held_gates(index)?;
            let options = self.document_write_options(&index.collection);
            let publication = self
                .midge
                .publish_vector_index_with_backfill(index, sql_index, rows, &options)
                .map_err(CassieError::from);
            let report = match publication {
                Ok(report) => report,
                Err(error) => {
                    self.runtime.invalidate_execution_result_cache();
                    if let Ok(epoch) = self.midge.data_epoch() {
                        if epoch != self.runtime.data_epoch() {
                            self.runtime.set_data_epoch(epoch);
                            let _ = crate::executor::mark_source_projections_stale_external(
                                self,
                                &index.collection,
                            );
                            let _ = self.refresh_projection_metadata(&index.collection);
                            let _ = crate::executor::sync_derived_maintenance_debt_external(
                                self,
                                &index.collection,
                            );
                        }
                    }
                    return Err(error);
                }
            };
            self.register_vector_index(index.clone());
            if let Some(metadata) = sql_index {
                self.catalog.register_index(metadata.clone());
            }
            self.runtime
                .record_projection_write_batch(index.collection.clone(), &report.stats);
            if let Some(epoch) = report.data_epoch {
                self.runtime.set_data_epoch(epoch);
            }
            let _ =
                crate::executor::sync_derived_maintenance_debt_external(self, &index.collection);
            self.refresh_document_write_metadata(&index.collection, report.row_delta, &report.stats)
        })
    }

    fn prepare_vector_backfill_with_held_gates(
        &self,
        index: &VectorIndexRecord,
    ) -> Result<Vec<(String, serde_json::Value)>, CassieError> {
        if index.source_field == index.field {
            return Ok(Vec::new());
        }
        let batch = self.new_statement_batch(None)?;
        let mut rows = Vec::new();
        let mut validated = false;
        self.midge.visit_table_rows(&index.collection, |document| {
            let Some(object) = document.payload.as_object() else {
                return Ok(());
            };
            let has_embedding = object
                .get(&index.field)
                .is_some_and(|value| !value.is_null());
            let Some(source_value) = object
                .get(&index.source_field)
                .filter(|value| !value.is_null())
            else {
                return Ok(());
            };
            if has_embedding {
                return Ok(());
            }
            if !validated {
                self.validate_embedding_compatibility(index, None)?;
                validated = true;
            }
            let embedding = self.embed_source_value(index, source_value)?;
            let mut payload = document.payload.clone();
            if let Some(object) = payload.as_object_mut() {
                object.insert(index.field.clone(), embedding);
            }
            let payload = self.prepare_document_write_for_session(
                Some(batch.session()),
                &index.collection,
                payload,
                false,
                Some(&document.id),
            )?;
            self.put_prepared_document_for_session(
                Some(batch.session()),
                &index.collection,
                document.id.clone(),
                payload.clone(),
            )?;
            rows.push((document.id, payload));
            Ok::<_, CassieError>(())
        })?;
        super::vector_write::requests::ensure_embeddings_are_ready()?;
        Ok(rows)
    }
}
