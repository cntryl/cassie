//! Preserve the allocator boundary of typed identities retained by an image.

use super::catalog::{decode_record, read_records, RestoredDatabaseCatalog};
use crate::adapter::index_publication::PendingIndexPublication;
use crate::adapter::schema_cleanup::{PendingSchemaCleanup, PendingSchemaCleanupAction};
use crate::adapter::{key_encoding, AdapterTransaction, CassieError, RowSchema};
use crate::catalog::{CollectionMeta, ExtensionMeta, IndexMeta, ViewMeta};
use cassie_core::catalog::object_identity::normal_oid;
use cassie_core::types::object_id::FIRST_NORMAL_OBJECT_ID;
use cassie_sql::routine_declarations::VectorAnnCatalogIdentityIds;

impl RestoredDatabaseCatalog {
    pub(super) fn object_id_frontier(&self, tx: &AdapterTransaction) -> Result<u64, CassieError> {
        let rows = read_records(tx, key_encoding::row_schema_prefix(), |key, raw| {
            decode_record::<RowSchema>(key, raw).map(|schema| schema.relation_id)
        })?;
        let collections = read_records(
            tx,
            key_encoding::collection_metadata_prefix(),
            |key, raw| {
                decode_record::<CollectionMeta>(key, raw).map(|metadata| {
                    metadata
                        .storage_id
                        .max(metadata.row_type_object_id)
                        .max(metadata.row_array_object_id)
                })
            },
        )?;
        let pending_indexes =
            read_records(tx, key_encoding::index_publication_prefix(), |key, raw| {
                decode_record::<PendingIndexPublication>(key, raw)
                    .map(|pending| index_frontier(&pending.index))
            })?;
        let cleanups = read_records(tx, key_encoding::schema_cleanup_prefix(), |key, raw| {
            decode_record::<PendingSchemaCleanup>(key, raw).map(|pending| match pending.action {
                PendingSchemaCleanupAction::Table { relation_id, .. } => relation_id,
                PendingSchemaCleanupAction::Index { .. }
                | PendingSchemaCleanupAction::View { .. } => 0,
            })
        })?;
        let retired_projection_sources = self
            .projections
            .iter()
            .flat_map(|projection| &projection.versions)
            .filter_map(|version| version.source_generations.as_ref())
            .flat_map(|sources| sources.values().map(|source| source.relation_id));

        let highest = rows
            .into_iter()
            .chain(collections)
            .chain(pending_indexes)
            .chain(cleanups)
            .chain(retired_projection_sources)
            .chain(self.indexes.iter().map(index_frontier))
            .chain(self.namespaces.iter().map(|entry| entry.object_id))
            .chain(self.sequences.iter().map(|entry| entry.object_id))
            .chain(self.views.iter().map(view_frontier))
            .chain(self.functions.iter().map(|entry| entry.object_id))
            .chain(self.procedures.iter().map(|entry| entry.object_id))
            .chain(self.extensions.iter().map(extension_frontier))
            .max()
            .unwrap_or_default();
        if normal_oid(highest.saturating_add(1)).is_none() {
            return Err(CassieError::Unsupported(
                "database image exhausts the catalog object ID space".to_owned(),
            ));
        }
        Ok(highest)
    }
}

fn index_frontier(index: &IndexMeta) -> u64 {
    // Legacy hash OIDs occupy the upper half of the OID space. The old vector
    // OID interval was skipped by the raw allocator and is also not a floor.
    let allocated = index
        .catalog_oid()
        .filter(|oid| *oid < 0x8000_0000 && !(100_001..=132_767).contains(oid))
        .and_then(|oid| oid.checked_sub(FIRST_NORMAL_OBJECT_ID))
        .map_or(0, u64::from);
    allocated
        .max(index.storage_id().unwrap_or(0))
        .max(index.relation_id().unwrap_or(0))
}

fn view_frontier(view: &ViewMeta) -> u64 {
    view.extension_dependency_ids
        .iter()
        .chain(&view.function_dependency_ids)
        .copied()
        .fold(view.object_id, u64::max)
}

fn extension_frontier(extension: &ExtensionMeta) -> u64 {
    let base = [
        Some(extension.object_id),
        extension.digest_text_object_id,
        extension.digest_bytea_object_id,
        extension.vector_type_object_id,
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or_default();
    extension
        .vector_catalog_identities
        .as_ref()
        .map_or(base, |identity| {
            [
                base,
                identity.operators.l2,
                identity.operators.inner_product,
                identity.operators.cosine,
                vector_ann_frontier(&identity.hnsw),
                vector_ann_frontier(&identity.ivfflat),
            ]
            .into_iter()
            .max()
            .unwrap_or_default()
        })
}

fn vector_ann_frontier(ids: &VectorAnnCatalogIdentityIds) -> u64 {
    [
        ids.access_method,
        ids.l2_operator_family,
        ids.inner_product_operator_family,
        ids.cosine_operator_family,
        ids.l2_operator_class,
        ids.inner_product_operator_class,
        ids.cosine_operator_class,
    ]
    .into_iter()
    .max()
    .unwrap_or_default()
}
