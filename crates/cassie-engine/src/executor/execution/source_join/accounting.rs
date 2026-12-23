use std::mem::size_of;

use crate::executor::semantic::{SemanticKey, SemanticValue};
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::retained::{
    add, data_type_clone_bytes, grown_capacity, lookup_bytes, mul, serialized_json_bytes,
    value_clone_bytes,
};
use cassie_runtime::CassieError;

use super::{check_timeout, BatchRow, EquiJoinKeys, QueryError};

/// Joined output owns its row directory and copied payload through finalization.
#[derive(Debug)]
pub(super) struct JoinRows {
    rows: Vec<BatchRow>,
    slots: QueryMemoryReservation,
    memory: QueryMemoryReservation,
    controls: QueryExecutionControls,
}

impl JoinRows {
    pub(super) fn try_new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        Ok(Self {
            rows: Vec::new(),
            slots: controls.reserve_query_memory(0)?,
            memory: controls.reserve_query_memory(0)?,
            controls: controls.clone(),
        })
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The builder runs only after admission and may reject a candidate without retaining it.
    pub(super) fn try_push_combined(
        &mut self,
        left: &BatchRow,
        right: &BatchRow,
        build: impl FnOnce() -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        self.try_push_joined(&[left, right], build)
    }

    /// [`Self::try_push_combined`] for a row combined from every row of `rows`.
    pub(super) fn try_push_joined(
        &mut self,
        rows: &[&BatchRow],
        build: impl FnOnce() -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        check_timeout(&self.controls)?;
        self.push_payload(combined_payload_bytes(rows)?, build)
    }

    /// Admits a compact row directly, without requiring a second input row to copy.
    pub(super) fn try_push_payload(
        &mut self,
        bytes: usize,
        build: impl FnOnce() -> BatchRow,
    ) -> Result<(), QueryError> {
        check_timeout(&self.controls)?;
        self.push_payload(bytes, || Ok(Some(build())))?;
        Ok(())
    }

    fn push_payload(
        &mut self,
        bytes: usize,
        build: impl FnOnce() -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        let candidate_memory = self.memory.try_sibling(bytes)?;
        let candidate = build()?;
        check_timeout(&self.controls)?;
        let Some(candidate) = candidate else {
            return Ok(false);
        };
        grow_vec(&mut self.rows, 1, &mut self.slots)?;
        self.rows.push(candidate);
        self.memory.absorb(candidate_memory);
        Ok(true)
    }

    pub(super) fn into_parts(
        self,
    ) -> (
        QueryMemoryReservation,
        QueryMemoryReservation,
        Vec<BatchRow>,
    ) {
        (self.slots, self.memory, self.rows)
    }
}

/// Exact-capacity combined entries/aliases/types plus eager lookup and one output-row slot.
pub(in crate::executor::execution) fn combined_row_bytes(
    left: &BatchRow,
    right: &BatchRow,
) -> Result<usize, CassieError> {
    add(
        size_of::<BatchRow>(),
        combined_payload_bytes(&[left, right])?,
    )
}

fn combined_payload_bytes(rows: &[&BatchRow]) -> Result<usize, CassieError> {
    let (mut entries, mut aliases) = (0, 0);
    for row in rows {
        entries = add(entries, row.entries().len())?;
        aliases = add(aliases, row.aliases().len())?;
    }
    let mut names = 0;
    let mut bytes = add(
        mul(entries, size_of::<(String, Value)>())?,
        mul(aliases, size_of::<(String, usize)>())?,
    )?;
    for row in rows {
        bytes = add(bytes, entries_heap(row)?)?;
        names = add(names, row_names_bytes(row)?)?;
    }
    bytes = add(bytes, lookup_bytes(add(entries, aliases)?, names)?)?;
    if rows.iter().any(|row| !row.data_types().is_empty()) {
        bytes = add(bytes, type_arc_bytes(entries)?)?;
        for row in rows {
            for data_type in row.data_types().iter().take(row.entries().len()) {
                bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
            }
        }
    }
    Ok(bytes)
}

/// A copied row's owned buffers, including shared type metadata as a conservative lifetime bound.
pub(super) fn cloned_row_bytes(row: &BatchRow) -> Result<usize, CassieError> {
    let entries = row.entries().len();
    let aliases = row.aliases().len();
    let mut bytes = add(
        size_of::<BatchRow>(),
        add(
            mul(entries, size_of::<(String, Value)>())?,
            mul(aliases, size_of::<(String, usize)>())?,
        )?,
    )?;
    bytes = add(bytes, entries_heap(row)?)?;
    bytes = add(
        bytes,
        lookup_bytes(add(entries, aliases)?, row_names_bytes(row)?)?,
    )?;
    if let Some(types) = row.shared_data_types() {
        bytes = add(bytes, type_arc_bytes(types.capacity())?)?;
        for data_type in types.iter() {
            bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
        }
    }
    Ok(bytes)
}

/// Moving a retained row preserves spare buffers that a fresh clone can discard.
pub(super) fn moved_row_bytes(row: &BatchRow) -> Result<usize, CassieError> {
    add(cloned_row_bytes(row)?, row.retained_buffer_spare_bytes()?)
}

fn entries_heap(row: &BatchRow) -> Result<usize, CassieError> {
    let mut bytes = 0;
    for (name, value) in row.entries() {
        bytes = add(bytes, add(name.len(), value_clone_bytes(value)?)?)?;
    }
    for (name, _) in row.aliases() {
        bytes = add(bytes, name.len())?;
    }
    Ok(bytes)
}

fn row_names_bytes(row: &BatchRow) -> Result<usize, CassieError> {
    row.entries()
        .iter()
        .map(|(name, _)| name.len())
        .chain(row.aliases().iter().map(|(name, _)| name.len()))
        .try_fold(0, add)
}

fn type_arc_bytes(capacity: usize) -> Result<usize, CassieError> {
    add(
        size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
        mul(capacity, size_of::<DataType>())?,
    )
}

/// Join key selectors resolve exact entry/alias names before choosing these indexed paths.
fn exact_key_value<'a>(row: &'a BatchRow, column: &str) -> Option<&'a Value> {
    row.entries()
        .iter()
        .find(|(name, _)| name == column)
        .map(|(_, value)| value)
        .or_else(|| {
            row.aliases()
                .iter()
                .find(|(name, _)| name == column)
                .and_then(|(_, index)| row.entries().get(*index))
                .map(|(_, value)| value)
        })
}

pub(super) fn join_key_bytes(
    row: &BatchRow,
    column: &str,
    domain: NumericComparisonDomain,
) -> Result<usize, CassieError> {
    join_key_bytes_with_nulls(row, column, domain, false)
}

pub(super) fn join_key_bytes_with_nulls(
    row: &BatchRow,
    column: &str,
    domain: NumericComparisonDomain,
    nulls_equal: bool,
) -> Result<usize, CassieError> {
    let Some(value) = exact_key_value(row, column).filter(|value| nulls_equal || !value.is_null())
    else {
        return Ok(0);
    };
    let heap = match value {
        Value::String(text) => text.len().max(27),
        Value::Vector(vector) => mul(vector.values.len(), size_of::<u32>())?,
        Value::Json(value) => mul(serialized_json_bytes(value)?, 2)?.max(128),
        // Numeric key normalization formats only integral values within the i64 range.
        Value::Float64(_) => 64,
        Value::Int64(_) if domain == NumericComparisonDomain::Float8 => 64,
        Value::Null | Value::Bool(_) | Value::Int64(_) => 0,
        Value::Typed(typed) => typed.heap_bytes().max(64),
        Value::Array(_) => cassie_runtime::memory::retained::value_clone_bytes(value)?,
    };
    add(size_of::<SemanticValue>(), heap)
}

/// Reusable parser/candidate scratch plus lookup tables first materialized by `row.get`.
pub(super) fn key_lookup_scratch_bytes(
    rows: &[BatchRow],
    column: &str,
) -> Result<usize, CassieError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let longest_name = rows
        .iter()
        .flat_map(|row| {
            row.entries()
                .iter()
                .map(|(name, _)| name.len())
                .chain(row.aliases().iter().map(|(name, _)| name.len()))
        })
        .max()
        .unwrap_or(0);
    let mut bytes = add(512, add(mul(column.len(), 32)?, mul(longest_name, 8)?)?)?;
    for row in rows.iter().filter(|row| !row.lookup_initialized()) {
        bytes = add(
            bytes,
            lookup_bytes(
                add(row.entries().len(), row.aliases().len())?,
                row_names_bytes(row)?,
            )?,
        )?;
    }
    Ok(bytes)
}

/// Exact non-NULL key count bounds the table before any key is constructed.
pub(super) fn hash_build_capacity(rows: &[BatchRow], column: &str) -> usize {
    hash_build_capacity_with_nulls(rows, column, false)
}

pub(super) fn hash_build_capacity_with_nulls(
    rows: &[BatchRow],
    column: &str,
    nulls_equal: bool,
) -> usize {
    rows.iter()
        .filter(|row| {
            exact_key_value(row, column).is_some_and(|value| nulls_equal || !value.is_null())
        })
        .count()
}

/// Full table and worst-case singleton group capacities are admitted before any build key.
pub(super) fn hash_build_bytes<T>(
    rows: &[BatchRow],
    column: &str,
    domain: NumericComparisonDomain,
) -> Result<usize, CassieError> {
    hash_build_bytes_with_nulls::<T>(rows, column, domain, false)
}

pub(super) fn hash_build_bytes_with_nulls<T>(
    rows: &[BatchRow],
    column: &str,
    domain: NumericComparisonDomain,
    nulls_equal: bool,
) -> Result<usize, CassieError> {
    let mut count = 0;
    let mut bytes = key_lookup_scratch_bytes(rows, column)?;
    for row in rows {
        let key_bytes = join_key_bytes_with_nulls(row, column, domain, nulls_equal)?;
        if key_bytes != 0 {
            count = add(count, 1)?;
            bytes = add(bytes, key_bytes)?;
        }
    }
    bytes = add(
        bytes,
        crate::types::semantic_index::KeyedMap::<SemanticKey, Vec<T>>::build_storage_bytes(count)?,
    )?;
    add(bytes, mul(mul(count, 4)?, size_of::<T>())?)
}

/// Includes keys, both fallible-collect capacities and stable-sort temporary slots.
pub(super) fn keyed_rows_bytes<T>(
    left: &[BatchRow],
    right: &[BatchRow],
    keys: &[EquiJoinKeys],
) -> Result<usize, CassieError> {
    let capacity = add(
        grown_capacity(left.len(), 4)?,
        grown_capacity(right.len(), 4)?,
    )?;
    let mut bytes = mul(add(capacity, left.len().max(right.len()))?, size_of::<T>())?;
    let mut scratch = 0;
    for key in keys {
        scratch = scratch
            .max(key_lookup_scratch_bytes(left, &key.left)?)
            .max(key_lookup_scratch_bytes(right, &key.right)?);
    }
    bytes = add(bytes, scratch)?;
    let left = left.iter().map(|row| (row, true));
    for (row, is_left) in left.chain(right.iter().map(|row| (row, false))) {
        for key in keys {
            let column = if is_left { &key.left } else { &key.right };
            let key_bytes = join_key_bytes_with_nulls(row, column, key.domain, key.nulls_equal)?;
            bytes = add(bytes, key_bytes)?;
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::combine_rows;
    use super::*;
    use crate::config::CassieRuntimeLimits;

    const SLOT_BYTES: usize = size_of::<BatchRow>();

    struct GrowthFixture {
        controls: QueryExecutionControls,
        output: JoinRows,
        left: BatchRow,
        candidate: BatchRow,
        existing_payload: usize,
        candidate_payload: usize,
        overlap: usize,
    }

    impl GrowthFixture {
        fn new(shortfall: usize) -> Self {
            let left = BatchRow::new(vec![("id".to_owned(), Value::Int64(3))]);
            let initial = BatchRow::new(vec![("label".to_owned(), Value::String("a".to_owned()))]);
            let candidate = BatchRow::new(vec![(
                "label".to_owned(),
                Value::String("longer".to_owned()),
            )]);
            let existing_payload =
                4 * (combined_row_bytes(&left, &initial).expect("row size") - SLOT_BYTES);
            let candidate_payload =
                combined_row_bytes(&left, &candidate).expect("row size") - SLOT_BYTES;
            let overlap = (4 + 8) * SLOT_BYTES + existing_payload + candidate_payload;
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: overlap - shortfall,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            );
            let mut output = JoinRows::try_new(&controls).expect("join output");
            for _ in 0..4 {
                assert!(output
                    .try_push_combined(&left, &initial, || combine_rows(&left, &initial).map(Some))
                    .expect("initial output fits"));
            }
            Self {
                controls,
                output,
                left,
                candidate,
                existing_payload,
                candidate_payload,
                overlap,
            }
        }
    }

    #[test]
    fn should_release_unretained_join_candidates_without_changing_output() {
        // Arrange
        let GrowthFixture {
            controls,
            mut output,
            left,
            candidate,
            existing_payload,
            ..
        } = GrowthFixture::new(1);

        // Act
        let refused = output.try_push_combined(&left, &candidate, || {
            combine_rows(&left, &candidate).map(Some)
        });
        let filtered = output.try_push_combined(&left, &candidate, || Ok(None));

        // Assert
        assert!(matches!(
            refused,
            Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
        ));
        assert!(!filtered.expect("filtered row needs no replacement"));
        assert_eq!(output.len(), 4);
        assert_eq!(output.rows.capacity(), 4);
        for row in &output.rows {
            assert_eq!(row.get("id"), Some(&Value::Int64(3)));
            assert_eq!(row.get("label"), Some(&Value::String("a".to_owned())));
        }
        assert_eq!(
            controls.current_query_memory_bytes(),
            existing_payload + 4 * SLOT_BYTES
        );
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_admit_join_output_at_exact_overlapping_directory_capacity() {
        // Arrange
        let GrowthFixture {
            controls,
            mut output,
            left,
            candidate,
            existing_payload,
            candidate_payload,
            overlap,
        } = GrowthFixture::new(0);

        // Act
        let accepted = output.try_push_combined(&left, &candidate, || {
            combine_rows(&left, &candidate).map(Some)
        });

        // Assert
        assert!(accepted.expect("both output directories fit"));
        assert_eq!(output.len(), 5);
        assert_eq!(output.rows.capacity(), 8);
        assert_eq!(output.rows[4].get("label"), candidate.get("label"));
        assert_eq!(controls.peak_query_memory_bytes(), overlap);
        assert_eq!(
            controls.current_query_memory_bytes(),
            existing_payload + candidate_payload + 8 * SLOT_BYTES,
        );
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
