use super::schema_ops_helpers::{self, PendingFieldDrop};
use super::{CassieError, Midge, PendingFieldRename};
use crate::catalog::IndexKind;

const UNIQUE_RESERVATION_RENAME_BATCH_SIZE: usize = 5_000;

pub(super) fn complete_field_rename_data(
    midge: &Midge,
    pending: &PendingFieldRename,
) -> Result<(), CassieError> {
    let collection = &pending.collection;
    let generation =
        begin_field_schema_change_maintenance(midge, collection, pending.target_generation)?;
    rename_unique_constraint_reservations(
        midge,
        collection,
        &pending.current_name,
        &pending.next_name,
    )?;
    schema_ops_helpers::rename_normalized_vector_records(
        midge,
        collection,
        &pending.current_name,
        &pending.next_name,
    );
    rebuild_indexes_naming(midge, collection, &pending.next_name)?;
    midge.complete_column_batch_maintenance(collection, generation, None)?;
    midge.complete_projection_hash_maintenance(collection, generation, 0)?;
    Ok(())
}

/// Rebuilds the indexes that use `field`. The others keep their entries: a
/// change of a column that they do not name leaves every value of theirs alone.
fn rebuild_indexes_naming(midge: &Midge, collection: &str, field: &str) -> Result<(), CassieError> {
    for index in midge.list_indexes()? {
        if index.collection != collection
            || !index
                .references_field_checked(field)
                .map_err(CassieError::Parse)?
        {
            continue;
        }
        match index.kind {
            IndexKind::Scalar => midge.rebuild_scalar_index_for_index(&index)?,
            IndexKind::TimeSeries => midge.rebuild_time_series_index_for_index(&index)?,
            _ => {}
        }
    }
    Ok(())
}

fn rename_unique_constraint_reservations(
    midge: &Midge,
    collection: &str,
    current_name: &str,
    next_name: &str,
) -> Result<(), CassieError> {
    let current_prefix =
        Midge::unique_constraint_reservation_field_prefix(collection, current_name);
    let next_prefix = Midge::unique_constraint_reservation_field_prefix(collection, next_name);
    loop {
        let entries = midge.raw_scan_prefix_page_for_collection(
            collection,
            &current_prefix,
            UNIQUE_RESERVATION_RENAME_BATCH_SIZE,
        )?;
        if entries.is_empty() {
            return Ok(());
        }
        let mut tx = midge.begin_data_rw_tx_for(collection)?;
        for (key, owner) in entries {
            let Some(value_suffix) = key.strip_prefix(current_prefix.as_slice()) else {
                continue;
            };
            let next_key = [next_prefix.as_slice(), value_suffix].concat();
            tx.put(next_key, owner, None).map_err(CassieError::from)?;
            tx.delete(key).map_err(CassieError::from)?;
        }
        tx.commit(midge.write_options_buffered())
            .map_err(CassieError::from)?;
    }
}

pub(super) fn complete_field_drop_data(
    midge: &Midge,
    pending: &PendingFieldDrop,
) -> Result<(), CassieError> {
    let generation = begin_field_schema_change_maintenance(
        midge,
        &pending.collection,
        pending.target_generation,
    )?;
    schema_ops_helpers::delete_dropped_field_data(
        midge,
        &pending.collection,
        &pending.field,
        &schema_ops_helpers::DroppedCollectionIndexes {
            columns: pending.column_names.clone(),
            column_storage_ids: pending.column_storage_ids.clone(),
            scalars: pending.scalar_names.clone(),
            scalar_reservation_generations: pending.scalar_reservation_generations.clone(),
            scalar_storage_ids: pending.scalar_storage_ids.clone(),
            time_series: pending.time_series_names.clone(),
            time_series_storage_ids: pending.time_series_storage_ids.clone(),
            fulltext: pending.fulltext_names.clone(),
            fulltext_storage_ids: pending.fulltext_storage_ids.clone(),
            vectors: pending.vector_names.clone(),
        },
    )?;
    midge.complete_column_batch_maintenance(&pending.collection, generation, None)?;
    midge.complete_projection_hash_maintenance(&pending.collection, generation, 0)?;
    Ok(())
}

fn begin_field_schema_change_maintenance(
    midge: &Midge,
    collection: &str,
    target_generation: u64,
) -> Result<u64, CassieError> {
    let current_generation = midge.collection_generation(collection)?;
    let generation = current_generation.max(target_generation);
    let mut tx = midge.begin_data_rw_tx_for(collection)?;
    if current_generation < target_generation {
        midge.advance_generation_keeping_indexes_in_tx(
            &mut tx,
            collection,
            (current_generation, generation),
        )?;
    }
    Midge::record_column_batch_maintenance_debt_in_tx(&mut tx, collection, generation)?;
    Midge::record_projection_hash_maintenance_debt_in_tx(&mut tx, collection, generation)?;
    tx.commit(midge.write_options_buffered())
        .map_err(CassieError::from)?;
    Ok(generation)
}
