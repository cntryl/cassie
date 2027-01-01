use std::mem::size_of;

use crate::executor::batch::RowCombiner;
use crate::executor::semantic::{SemanticKey, SemanticValue};
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::retained::{
    add, data_type_clone_bytes, grown_capacity, lookup_bytes, mul, serialized_json_bytes,
    value_clone_bytes,
};
use cassie_runtime::CassieError;

use super::{check_timeout, check_timeout_at, BatchRow, EquiJoinKeys, QueryError};

/// Joined output owns its row directory and copied payload through finalization.
#[derive(Debug)]
pub(super) struct JoinRows {
    rows: Vec<BatchRow>,
    combiner: RowCombiner,
    /// Whether any input row came from an operator, so the output does too.
    from_operator: bool,
    slots: QueryMemoryReservation,
    memory: QueryMemoryReservation,
    controls: QueryExecutionControls,
    /// Steps of the join so far, for the deadline cadence.
    steps: usize,
}

impl JoinRows {
    #[cfg(test)]
    pub(super) fn try_new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Self::with_combiner(controls, RowCombiner::new())
    }

    /// The output of a join, whose rows keep only what the plan still reads.
    pub(super) fn for_join(env: &super::SourceExecutionEnv<'_>) -> Result<Self, QueryError> {
        let combiner = env.columns.map_or_else(RowCombiner::new, |columns| {
            RowCombiner::keeping_names(columns.joined_rows())
        });
        Self::with_combiner(env.controls, combiner)
    }

    pub(super) fn with_combiner(
        controls: &QueryExecutionControls,
        combiner: RowCombiner,
    ) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        Ok(Self {
            rows: Vec::new(),
            combiner,
            from_operator: false,
            slots: controls.reserve_query_memory(0)?,
            memory: controls.reserve_query_memory(0)?,
            controls: controls.clone(),
            steps: 0,
        })
    }

    /// Checks cancellation at every step of the join that fills these rows,
    /// and the deadline at the runtime's cadence.
    pub(super) fn check_step(&mut self) -> Result<(), QueryError> {
        check_timeout_at(&self.controls, self.steps)?;
        self.steps = self.steps.wrapping_add(1);
        Ok(())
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
        build: impl FnOnce(&mut RowCombiner) -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        self.try_push_joined(&[left, right], build)
    }

    /// [`Self::try_push_combined`] for a row combined from every row of `rows`.
    pub(super) fn try_push_joined(
        &mut self,
        rows: &[&BatchRow],
        build: impl FnOnce(&mut RowCombiner) -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        self.check_step()?;
        // Rows keep sharing a layout once it exists, whether or not this one stays.
        self.memory.try_grow(self.combiner.layout_bytes(rows)?)?;
        self.from_operator |= rows.iter().any(|row| row.is_operator_row());
        let bytes = self.combiner.row_bytes(rows)?;
        self.push_payload(bytes, build)
    }

    /// Admits a compact row directly, without requiring a second input row to copy.
    pub(super) fn try_push_payload(
        &mut self,
        bytes: usize,
        build: impl FnOnce() -> BatchRow,
    ) -> Result<(), QueryError> {
        self.check_step()?;
        self.push_payload(bytes, |_| Ok(Some(build())))?;
        Ok(())
    }

    fn push_payload(
        &mut self,
        bytes: usize,
        build: impl FnOnce(&mut RowCombiner) -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<bool, QueryError> {
        let candidate_memory = self.memory.try_sibling(bytes)?;
        let candidate = build(&mut self.combiner)?;
        self.controls.check_canceled()?;
        let Some(candidate) = candidate else {
            return Ok(false);
        };
        grow_vec(&mut self.rows, 1, &mut self.slots)?;
        self.rows.push(candidate);
        self.memory.absorb(candidate_memory);
        Ok(true)
    }

    pub(super) const fn is_from_operator(&self) -> bool {
        self.from_operator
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
        mul(entries, size_of::<(ColumnName, Value)>())?,
        mul(aliases, size_of::<(ColumnName, usize)>())?,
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
    let Some(value) = row
        .get(column)
        .filter(|value| nulls_equal || !value.is_null())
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
    for row in rows {
        bytes = add(bytes, row.pending_lookup_bytes()?)?;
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
            row.get(column)
                .is_some_and(|value| nulls_equal || !value.is_null())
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

/// Includes copied keys, both fallible-collect capacities and stable-sort temporary slots.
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
            let left = BatchRow::new(vec![("id".into(), Value::Int64(3))]);
            let initial = BatchRow::new(vec![("label".into(), Value::String("a".to_owned()))]);
            let candidate =
                BatchRow::new(vec![("label".into(), Value::String("longer".to_owned()))]);
            // The rows have one layout, which is charged with the first of them.
            let mut rows = RowCombiner::new();
            let existing_payload = rows.layout_bytes(&[&left, &initial]).expect("layout size")
                + 4 * rows.row_bytes(&[&left, &initial]).expect("row size");
            let candidate_payload = rows.row_bytes(&[&left, &candidate]).expect("row size");
            assert_eq!(
                rows.layout_bytes(&[&left, &candidate])
                    .expect("shared layout"),
                0
            );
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
                    .try_push_combined(&left, &initial, |rows| Ok(Some(
                        rows.combine(&[&left, &initial])
                    )))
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
        let refused = output.try_push_combined(&left, &candidate, |rows| {
            Ok(Some(rows.combine(&[&left, &candidate])))
        });
        let filtered = output.try_push_combined(&left, &candidate, |_| Ok(None));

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
        let accepted = output.try_push_combined(&left, &candidate, |rows| {
            Ok(Some(rows.combine(&[&left, &candidate])))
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

    /// Refs #2780.
    #[test]
    fn should_read_the_deadline_of_a_join_once_per_batch_of_steps() {
        // Arrange
        let settings = cassie_runtime::controls::ExecutionSettings {
            query_timeout_ms: 1,
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let hour = std::time::Duration::from_secs(3600);
        let expired = QueryExecutionControls::from_limits(
            settings,
            started.checked_sub(hour).expect("earlier instant"),
        );
        let live = QueryExecutionControls::from_limits(settings, started + hour);
        let mut joined = JoinRows::try_new(&live).expect("rows");
        joined.check_step().expect("live step");
        joined.controls = expired;

        // Act
        let unread = (0..1000)
            .take_while(|_| joined.check_step().is_ok())
            .count();

        // Assert
        assert_eq!(unread, cassie_runtime::request::DEADLINE_CHECK_LANES - 1);
    }

    /// Refs #2780.
    #[test]
    fn should_notice_a_canceled_join_at_the_next_step() {
        // Arrange
        let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            cassie_runtime::controls::ExecutionSettings::default(),
            Instant::now(),
            cancellation.clone(),
        );
        let mut joined = JoinRows::try_new(&controls).expect("rows");
        joined.check_step().expect("live step");

        // Act
        cancellation.cancel();
        let next = joined.check_step();

        // Assert
        assert!(next.is_err());
    }
}
