//! Publish a prepared database image without replacing the server catalog.

use super::{Cassie, CassieError};
use crate::app::query_implicit_ddl::lock_publication;
use crate::catalog::{Catalog, DatabaseMeta, MaintenanceDebtMeta};
use crate::midge::adapter::{
    PublicationControlScope, RestoredDatabaseCatalog, StagedDatabaseFamily,
};
use crate::runtime::QueryExecutionControls;
use std::time::Instant;

impl Cassie {
    pub(super) fn publish_database_restore(
        &self,
        staged: &StagedDatabaseFamily,
        source: &str,
        entries: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), CassieError> {
        #[cfg(test)]
        super::publication_tests::pause_at(super::publication_tests::HydrationPoint::BeforeLoading);
        let catalog = self
            .midge
            .prepare_staged_database_restore(staged, source, entries)?;
        #[cfg(test)]
        super::publication_tests::pause_at(super::publication_tests::HydrationPoint::AfterLoading);

        let controls = PublicationControlScope::current_query_controls().unwrap_or_else(|| {
            QueryExecutionControls::from_limits(&self.runtime.limits(), Instant::now())
        });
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
        self.midge
            .publish_staged_database_restore(staged, catalog, |owner, catalog| {
                install_restored_database(&self.publication_catalog, owner, catalog);
            })?;
        Ok(())
    }
}

fn install_restored_database(
    live: &Catalog,
    owner: &DatabaseMeta,
    mut catalog: RestoredDatabaseCatalog,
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
    catalog.indexes.sort_unstable_by(|left, right| {
        left.catalog_oid()
            .is_none()
            .cmp(&right.catalog_oid().is_none())
            .then_with(|| left.collection.cmp(&right.collection))
            .then_with(|| left.name.cmp(&right.name))
    });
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
