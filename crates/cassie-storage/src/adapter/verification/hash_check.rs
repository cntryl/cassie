//! Compares the stored hashes of a table with its rows, one row at a time.

use std::mem::size_of;

use super::{
    build_root_hash_record, compute_row_hash_record, range_hash_record, require_complete_hashes,
    row_record, CassieError, IntegrityCounts, Midge, Query, RangeHashRecord, RootHashRecord,
    RowHashRecord, StoredHashState, RANGE_SEGMENT_SIZE,
};
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};

/// The memory that one row hash retains.
pub(super) fn row_hash_bytes(record: &RowHashRecord) -> usize {
    size_of::<RowHashRecord>()
        + record.projection_id.capacity()
        + record.version_id.as_ref().map_or(0, String::capacity)
        + record.collection.capacity()
        + record.row_id.capacity()
        + record.algorithm.capacity()
        + record.digest.capacity()
}

fn range_hash_bytes(record: &RangeHashRecord) -> usize {
    size_of::<RangeHashRecord>()
        + record.projection_id.capacity()
        + record.version_id.as_ref().map_or(0, String::capacity)
        + record.collection.capacity()
        + record.first_row_id.as_ref().map_or(0, String::capacity)
        + record.last_row_id.as_ref().map_or(0, String::capacity)
        + record.algorithm.capacity()
        + record.digest.capacity()
}

/// Computes the root of row hashes that arrive in the order of their ids. It
/// keeps the rows of one range and the hashes of the ranges before it.
pub(super) struct RootOfRows<'a> {
    collection: &'a str,
    schema_epoch: u32,
    row_count: usize,
    rows: Vec<RowHashRecord>,
    rows_memory: QueryMemoryReservation,
    ranges: Vec<RangeHashRecord>,
    ranges_memory: QueryMemoryReservation,
}

impl<'a> RootOfRows<'a> {
    pub(super) fn new(
        collection: &'a str,
        schema_epoch: u32,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Self, CassieError> {
        Ok(Self {
            collection,
            schema_epoch,
            row_count: 0,
            rows: Vec::new(),
            rows_memory: controls.reserve_query_memory(0)?,
            ranges: Vec::new(),
            ranges_memory: controls.reserve_query_memory(0)?,
        })
    }

    pub(super) fn push(&mut self, row: RowHashRecord) -> Result<(), CassieError> {
        self.rows_memory.try_grow(row_hash_bytes(&row))?;
        self.rows.push(row);
        self.row_count += 1;
        if self.rows.len() == RANGE_SEGMENT_SIZE {
            self.close_range()?;
        }
        Ok(())
    }

    fn close_range(&mut self) -> Result<(), CassieError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let range = range_hash_record(
            self.collection,
            None,
            self.schema_epoch,
            self.ranges.len() as u64,
            &self.rows,
        );
        self.ranges_memory.try_grow(range_hash_bytes(&range))?;
        self.ranges.push(range);
        self.rows.clear();
        self.rows_memory.shrink_to(0);
        Ok(())
    }

    fn digest(self, generation: u64) -> Result<String, CassieError> {
        Ok(self.finish(generation)?.root.digest)
    }

    /// The root and the hashes of all ranges.
    pub(super) fn finish(mut self, generation: u64) -> Result<FinishedHashes, CassieError> {
        self.close_range()?;
        let root = build_root_hash_record(
            self.collection,
            None,
            self.schema_epoch,
            generation,
            self.row_count,
            &self.ranges,
        );
        Ok(FinishedHashes {
            root,
            ranges: self.ranges,
            _memory: self.ranges_memory,
        })
    }
}

/// The hashes above the rows, with the memory that the ranges take.
pub(super) struct FinishedHashes {
    pub(super) root: RootHashRecord,
    pub(super) ranges: Vec<RangeHashRecord>,
    _memory: QueryMemoryReservation,
}

/// The next readable row hash. Keys end in the row id, so the hashes arrive in
/// the order of the rows.
fn next_stored_hash(
    collection: &str,
    scan: &mut cntryl_midge::ScanIterator<'_>,
) -> Result<Option<RowHashRecord>, CassieError> {
    for entry in scan {
        let (key, value) = entry.map_err(CassieError::from)?;
        let record = row_record::row_id(collection, &key)
            .and_then(|row_id| row_record::decode(collection, row_id, &value));
        if record.is_some() {
            return Ok(record);
        }
    }
    Ok(None)
}

pub(super) fn verify_projection_hash_component(
    midge: &Midge,
    collection: &str,
    hashes: bool,
    checked_components: &mut Vec<String>,
    skipped_components: &mut Vec<String>,
    stats: &mut IntegrityCounts,
) -> Result<(), CassieError> {
    if !hashes {
        skipped_components.push("hashes".to_string());
        return Ok(());
    }
    checked_components.push("hashes".to_string());

    let row_schema = midge.row_schema(collection)?;
    let controls = Midge::build_controls();
    let mut stored_root = RootOfRows::new(collection, row_schema.schema_version, &controls)?;
    let mut expected_root = RootOfRows::new(collection, row_schema.schema_version, &controls)?;

    let tx = midge.begin_data_readonly_tx_for(collection)?;
    require_complete_hashes(&tx, collection)?;
    let mut scan = tx
        .scan(&Query::new().prefix(Midge::row_hash_prefix(collection).into()))
        .map_err(CassieError::from)?;
    let mut stored = next_stored_hash(collection, &mut scan)?;
    midge.visit_table_rows(collection, |row| {
        // A hash without a row counts only for the stored root.
        while let Some(orphan) = stored.take_if(|stored| stored.row_id < row.id) {
            stored_root.push(orphan)?;
            stored = next_stored_hash(collection, &mut scan)?;
        }
        let expected = compute_row_hash_record(
            collection,
            collection,
            None,
            &row_schema,
            &row.id,
            &row.payload,
        );
        if let Some(actual) = stored.take_if(|stored| stored.row_id == row.id) {
            if actual.digest != expected.digest {
                stats.mismatches += 1;
            } else if actual.state != StoredHashState::Current {
                stats.stale += 1;
            }
            stored_root.push(actual)?;
            stored = next_stored_hash(collection, &mut scan)?;
        } else {
            stats.missing += 1;
        }
        expected_root.push(expected)
    })?;
    while let Some(orphan) = stored.take() {
        stored_root.push(orphan)?;
        stored = next_stored_hash(collection, &mut scan)?;
    }

    let root = midge.root_hash(collection)?;
    if expected_root.row_count == 0 {
        if root.is_none() {
            stats.missing += 1;
        }
        return Ok(());
    }
    if midge.list_range_hashes(collection)?.is_empty() {
        stats.missing += 1;
    }
    let generation = midge.collection_generation(collection)?;
    match root {
        // A damaged row or row hash is counted above. The root is damaged only
        // when it fits neither the stored hashes nor the rows.
        Some(actual) => {
            if actual.digest != stored_root.digest(generation)?
                && actual.digest != expected_root.digest(generation)?
            {
                stats.mismatches += 1;
            }
        }
        None => stats.missing += 1,
    }
    Ok(())
}
