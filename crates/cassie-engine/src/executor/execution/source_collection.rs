use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};

use crate::types::ColumnName;

use super::source_rows::RowQualifier;
use super::{check_timeout, scan, Batch, BatchRow, QueryError, SourceExecutionEnv};

/// Retain the full converter's original lease through qualification and source handoff.
pub(super) fn scan_collection(
    env: &SourceExecutionEnv<'_>,
    collection: &str,
    row_budget: Option<usize>,
    qualify: bool,
    qualifier: &str,
    traversal: cassie_storage::adapter::RowTraversal<'_>,
) -> Result<Vec<Batch>, QueryError> {
    let reads = env
        .columns
        .map(|columns| move |field: &str| columns.reads(field));
    let (mut batches, mut memory) = scan::scan_limit_retained_with_traversal(
        env.cassie,
        env.session,
        collection,
        row_budget,
        traversal,
        reads.as_ref().map(|reads| reads as &dyn Fn(&str) -> bool),
        env.controls,
    )?;
    check_timeout(env.controls)?;
    if batches.iter().all(Vec::is_empty) {
        return Ok(batches);
    }

    // The converter already owns all row bodies, type metadata, and batch slots. The
    // shared Arc and newly qualified aliases/lookups are additional retained state.
    memory.try_grow(size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>())?;
    if qualify {
        memory.try_grow(rows_qualification_bytes(
            qualifier,
            batches.iter().flatten(),
        )?)?;
        let _scratch = qualification_scratch(env, qualifier)?;
        let mut qualifier = RowQualifier::new(qualifier);
        for row in batches.iter_mut().flatten() {
            check_timeout(env.controls)?;
            // Move each body in place so qualification does not allocate another row
            // container while the converter's original batch buffers remain live.
            let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
            *row = qualifier.qualify(owned);
        }
    }
    check_timeout(env.controls)?;
    let memory = Arc::new(memory);
    for row in batches.iter_mut().flatten() {
        let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = owned.with_query_memory(Some(Arc::clone(&memory)));
    }
    check_timeout(env.controls)?;
    Ok(batches)
}

/// The aliases and lookup that qualifying `rows` in this order allocates. Rows
/// next to a row with equal names share them.
pub(super) fn rows_qualification_bytes<'a>(
    collection: &str,
    rows: impl IntoIterator<Item = &'a BatchRow>,
) -> Result<usize, cassie_runtime::CassieError> {
    let mut bytes = 0;
    let mut previous: Option<&BatchRow> = None;
    for row in rows {
        if previous.is_none_or(|previous| !previous.has_names_of(row)) {
            bytes = add(bytes, row_qualification_bytes(collection, row)?)?;
        }
        previous = Some(row);
    }
    Ok(bytes)
}

pub(super) fn row_qualification_bytes(
    collection: &str,
    row: &BatchRow,
) -> Result<usize, cassie_runtime::CassieError> {
    let names = row
        .entries()
        .iter()
        .try_fold(0, |bytes, (name, _)| add(bytes, name.len()))?;
    qualification_bytes(collection, row.entries().len(), names, row.aliases().len())
}

pub(super) fn qualification_scratch(
    env: &SourceExecutionEnv<'_>,
    collection: &str,
) -> Result<QueryMemoryReservation, QueryError> {
    // Qualifier parsing builds component/suffix strings before BatchRow's eager lookup.
    Ok(env
        .controls
        .reserve_query_memory(add(512, mul(collection.len(), 64)?)?)?)
}

/// One relation's aliases and lookup, whose text is one shared copy.
pub(super) fn qualification_bytes(
    collection: &str,
    entries: usize,
    names: usize,
    old_aliases: usize,
) -> Result<usize, cassie_runtime::CassieError> {
    // Dots inside quoted components only increase this upper bound. Canonical qualifier
    // suffixes cannot exceed the conservatively escaped full relation name below.
    let variants = add(collection.bytes().filter(|byte| *byte == b'.').count(), 1)?;
    let maximum_qualifier = add(mul(collection.len(), 2)?, mul(variants, 2)?)?;
    let alias_names = mul(
        variants,
        add(
            names,
            mul(entries, ColumnName::text_bytes(add(maximum_qualifier, 1)?))?,
        )?,
    )?;
    let aliases = add(old_aliases, mul(entries, variants)?)?;
    let slots = mul(aliases, size_of::<(ColumnName, usize)>())?;
    let lookup = hash_table_bytes::<(ColumnName, usize)>(add(entries, aliases)?)?;
    add(
        BatchRow::SHAPE_BYTES,
        add(slots, add(alias_names, lookup)?)?,
    )
}
