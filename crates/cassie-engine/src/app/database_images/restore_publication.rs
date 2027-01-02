//! Publish a prepared database image without replacing the server catalog.

use super::Cassie;
use crate::app::query_implicit_ddl::lock_publication;
use crate::catalog::{Catalog, DatabaseMeta, IndexMeta, MaintenanceDebtMeta};
use crate::midge::adapter::PublicationControlScope;
use cassie_core::catalog::object_identity::available_legacy_index_oid;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{
    QueryStorageRequest, RestoredDatabaseCatalog, StagedDatabaseFamily, UnrepairedIndex,
};
use std::time::Instant;

impl Cassie {
    pub(super) fn publish_database_restore(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        image_layout: &str,
        entries: &[(Vec<u8>, Vec<u8>)],
        cancellation: &QueryCancellationHandle,
    ) -> Result<(), CassieError> {
        let (feedback, unrepaired) = match self.prepare_and_publish_database_restore(
            staged,
            source,
            image_layout,
            entries,
            cancellation,
        ) {
            Ok(published) => published,
            Err(error) => {
                // Outcome-unknown publication latches recovery, which prevents
                // cleanup from discarding a family that may have been published.
                let _ = self.midge.abort_staged_database_family(staged);
                return Err(error);
            }
        };
        self.feedback_pending.lock().discard();
        let cleared = self.midge.clear_runtime_feedback_records();
        self.runtime
            .record_storage_access("schema", true, cleared.is_ok());
        self.feedback_reconciliation_required
            .store(cleared.is_err(), std::sync::atomic::Ordering::SeqCst);
        cleared
            .map_err(|error| CassieError::Storage(format!("clear operator feedback: {error}")))?;
        drop(feedback);
        self.report_outdated_indexes(&staged.metadata.name);
        // The database is published, so a failed report must not fail RESTORE.
        if let Err(error) = self.report_unrepaired_indexes(unrepaired) {
            tracing::warn!(
                database = %staged.metadata.name,
                %error,
                "the unused indexes of the restored database are not listed"
            );
        }
        self.run_deferred_schema_cleanup()
    }

    fn prepare_and_publish_database_restore(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        image_layout: &str,
        entries: &[(Vec<u8>, Vec<u8>)],
        cancellation: &QueryCancellationHandle,
    ) -> Result<(parking_lot::MutexGuard<'_, ()>, Vec<UnrepairedIndex>), CassieError> {
        #[cfg(test)]
        super::publication_tests::pause_at(super::publication_tests::HydrationPoint::BeforeLoading);
        let controls = PublicationControlScope::current_query_controls().unwrap_or_else(|| {
            QueryExecutionControls::with_cancellation(
                &self.runtime.limits(),
                Instant::now(),
                cancellation.clone(),
            )
        });
        let mut catalog = self
            .midge
            .prepare_staged_database_restore(staged, source, entries)?;
        // The image may predate the key forms that this store already uses.
        self.midge.upgrade_staged_index_keys(staged, image_layout)?;
        self.midge
            .reconcile_staged_column_batch_indexes(staged, &controls.storage_request())?;
        // It may also hold time-series indexes without an entry for every row.
        // Like the maintenance at startup, their check has no statement deadline.
        let mut maintenance = controls.clone();
        maintenance.deadline = None;
        let unrepaired = self
            .midge
            .reconcile_staged_time_series_indexes(staged, &maintenance.storage_request())?;
        #[cfg(test)]
        super::publication_tests::pause_at(super::publication_tests::HydrationPoint::AfterLoading);
        let _intent = self.publication_intent.announce();
        let _publication = lock_publication(self, &controls, || {})?;
        if self
            .publication_catalog
            .database_exists(&staged.metadata.name)
        {
            return Err(CassieError::InvalidQuery(format!(
                "restore target database '{}' already exists",
                staged.metadata.name
            )));
        }
        let reassigned_indexes =
            assign_restored_index_oids(&self.publication_catalog, &mut catalog.indexes)?;
        // Retain feedback serialization after the app writer leaves so stale
        // records can be retired before a reader persists new-epoch feedback.
        let feedback = self.feedback_persistence_lock.lock();
        let schema_epoch = self.midge.publish_staged_database_restore(
            staged,
            catalog,
            &reassigned_indexes,
            |owner, catalog| {
                install_restored_database(&self.publication_catalog, owner, catalog);
            },
        )?;
        self.runtime.record_storage_access("schema", true, true);
        self.runtime.set_schema_epoch(schema_epoch);
        self.invalidate_plan_cache();
        self.runtime.invalidate_execution_result_cache();
        Ok((feedback, unrepaired))
    }
}

fn assign_restored_index_oids(
    live: &Catalog,
    indexes: &mut [IndexMeta],
) -> Result<Vec<IndexMeta>, CassieError> {
    if indexes.iter().all(|index| index.catalog_oid().is_some()) {
        return Ok(Vec::new());
    }
    let mut occupied = live.registered_index_oids();
    occupied.extend(indexes.iter().filter_map(IndexMeta::catalog_oid));
    let mut reassigned = Vec::new();
    for index in indexes
        .iter_mut()
        .filter(|index| index.catalog_oid().is_none())
    {
        let candidate = crate::catalog::object_identity::catalog_index_oid(index);
        let oid = available_legacy_index_oid(candidate, |oid| occupied.contains(&oid));
        occupied.insert(oid);
        index.set_catalog_oid_if_missing(oid);
        if index.catalog_oid() != Some(oid) {
            return Err(CassieError::Parse(format!(
                "restored index '{}' has an invalid catalog OID",
                index.name
            )));
        }
        // Hydration can reproduce the original candidate. A collision's
        // replacement must stay reserved when startup visits databases anew.
        if oid != candidate {
            reassigned.push(index.clone());
        }
    }
    Ok(reassigned)
}

fn install_restored_database(
    live: &Catalog,
    owner: &DatabaseMeta,
    catalog: RestoredDatabaseCatalog,
) {
    for namespace in catalog.namespaces {
        live.register_namespace_meta(namespace);
    }
    for collection in catalog.collections {
        let name = collection.metadata.name.clone();
        live.register_collection_meta_with_constraints(
            collection.metadata,
            collection
                .schema
                .fields
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect(),
            crate::catalog::constraints::attach_storage_constraints(collection.constraints),
        );
        if let Some(stats) = collection.cardinality {
            live.hydrate_cardinality_stats(&name, stats);
        }
    }
    for projection in catalog.projections {
        live.register_projection_metadata(projection);
    }
    for mut index in catalog.indexes {
        index.clear_storage_ids();
        live.register_index(index);
    }
    for index in catalog.vector_indexes {
        live.register_vector_index(index);
    }
    for sequence in catalog.sequences {
        live.register_sequence(sequence);
    }
    for view in catalog.views {
        live.register_view(view);
    }
    for function in catalog.functions {
        live.register_function(function);
    }
    for procedure in catalog.procedures {
        live.register_procedure(procedure);
    }
    for extension in catalog.extensions {
        live.register_extension(extension);
    }
    for composite in catalog.composite_types {
        live.register_composite_type(composite);
    }
    for rollup in catalog.rollups {
        live.register_rollup(rollup);
    }
    for policy in catalog.retention_policies {
        live.register_retention_policy(policy);
    }
    for comment in catalog.comments {
        live.register_object_comment(comment);
    }
    for debt in catalog.debts {
        live.register_maintenance_debt(MaintenanceDebtMeta::new(
            debt.collection,
            debt.artifact,
            debt.target_generation,
            debt.retry_count,
            debt.last_error,
        ));
    }
    live.register_database_metadata(owner.clone());
}
