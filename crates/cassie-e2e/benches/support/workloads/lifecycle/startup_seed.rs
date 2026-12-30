//! Durable catalogue and cardinality setup for the Tier 3 startup fixture.

use std::collections::BTreeMap;

use cassie::app::Cassie;
use cassie::catalog::{CollectionCardinalityStats, CollectionMeta, CollectionStorageMode};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{
    NativePublicationControlScope, RowDecode, RowTraversal, StorageRequestContext,
};

use super::super::context::{
    bench_document_schema, populate_bench_collection, BenchContext, BenchIndexOptions,
};

/// # Errors
/// Returns fixture creation errors or an inconsistent durable relation identity.
pub fn prepare_startup_context(context: &BenchContext, rows: usize) -> Result<(), CassieError> {
    let cassie = &context.cassie;
    let collection = cassie.midge.canonical_collection_name(&context.collection);
    let schema = bench_document_schema();
    let created = cassie.midge.create_collection_with_meta(
        &collection,
        &schema,
        &CollectionMeta::new(&collection, None),
    )?;
    let native = durable_row_store_identity(cassie, &collection)?;
    if native.storage_id != created {
        return Err(identity_error());
    }
    cassie.catalog.register_collection_meta_with_constraints(
        native,
        schema
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect(),
        Vec::new(),
    );
    populate_bench_collection(context, rows, BenchIndexOptions::full())
}

/// # Errors
/// Returns count, identity, deadline, memory, or persistence errors before the fixture closes.
pub fn publish_startup_cardinality(
    context: &BenchContext,
    expected_rows: usize,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let cassie = &context.cassie;
    let collection = cassie.midge.canonical_collection_name(&context.collection);
    let request =
        StorageRequestContext::new(None, controls.interruption(), controls.request_memory());
    cassie.midge.with_transaction_write_gates(
        std::slice::from_ref(&collection),
        true,
        &request,
        || {
            let original = current_identity(cassie, &collection)?;
            let rows = cassie
                .midge
                .scan_rows_until_with_traversal::<CassieError, _>(
                    &collection,
                    RowDecode::Full,
                    RowTraversal::CompleteSource,
                    &request,
                    |_| Ok(true),
                )?;
            if rows != expected_rows {
                return Err(CassieError::Execution(format!(
                    "startup fixture holds {rows} native rows, expected {expected_rows}"
                )));
            }
            controls.check_interruption()?;
            if original != current_identity(cassie, &collection)? {
                return Err(identity_error());
            }
            let stats = CollectionCardinalityStats {
                built_generation: original.1,
                row_count_carry: 0,
                row_count: u64::try_from(rows).map_err(|_| {
                    CassieError::Execution("startup fixture row count exceeds u64".to_owned())
                })?,
                hydrated: true,
                indexes: BTreeMap::new(),
                fields: BTreeMap::new(),
            };
            {
                let _publication = NativePublicationControlScope::enter(Some(&request));
                controls.check_interruption()?;
                cassie.midge.save_cardinality_stats(&collection, &stats)?;
            }
            let persisted = cassie.midge.get_cardinality_stats(&collection)?;
            if persisted.as_ref() != Some(&stats)
                || original != current_identity(cassie, &collection)?
            {
                return Err(CassieError::Execution(
                    "startup fixture cardinality did not round trip at its native generation"
                        .to_owned(),
                ));
            }
            cassie.catalog.hydrate_cardinality_stats(&collection, stats);
            Ok(())
        },
    )
}

fn durable_row_store_identity(
    cassie: &Cassie,
    collection: &str,
) -> Result<CollectionMeta, CassieError> {
    let metadata = cassie
        .midge
        .collection_metadata(collection)?
        .ok_or_else(identity_error)?;
    let schema = cassie.midge.row_schema(collection)?;
    if !metadata.has_supported_storage_version()
        || metadata.name != collection
        || metadata.storage_mode != CollectionStorageMode::RowStore
        || metadata.storage_id == 0
        || metadata.storage_id != schema.relation_id
    {
        return Err(identity_error());
    }
    Ok(metadata)
}

fn current_identity(cassie: &Cassie, collection: &str) -> Result<(u64, u64), CassieError> {
    let native = durable_row_store_identity(cassie, collection)?;
    let registered = cassie
        .catalog
        .get_collection(collection)
        .ok_or_else(identity_error)?;
    if registered.name != native.name
        || registered.storage_id != native.storage_id
        || registered.storage_mode != native.storage_mode
    {
        return Err(identity_error());
    }
    Ok((
        native.storage_id,
        cassie.midge.collection_generation(collection)?,
    ))
}

fn identity_error() -> CassieError {
    CassieError::Execution(
        "startup fixture RowStore identity does not match durable storage".to_owned(),
    )
}
