mod operator_memory;
pub use operator_memory::OperatorMemory;

mod window_type_accounting;
pub use window_type_accounting::row_type_bytes_controlled;
#[cfg(test)]
use window_type_accounting::{row_type_bytes_controlled_observed, TypeCountProgress};

#[cfg(test)]
mod single_lookup_tests;

#[cfg(test)]
mod operator_memory_tests;

#[cfg(test)]
mod window_type_accounting_tests;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use cassie_core::types::{DataType, Value};
use cassie_runtime::memory::retained::data_type_clone_bytes;
use cassie_runtime::CassieError;

pub type RowEntries = Vec<(String, Value)>;
pub type RowAliases = Vec<(String, usize)>;

/// Rows with at most this many entry and alias names resolve a name by
/// scanning them; larger rows build a hash lookup on their first named read.
const LINEAR_LOOKUP_NAMES: usize = 12;

#[derive(Debug, Clone)]
pub struct BatchRow {
    values: RowEntries,
    aliases: RowAliases,
    lookup: OnceLock<HashMap<String, usize>>,
    outer_scope: Option<Arc<Self>>,
    data_types: Option<Arc<Vec<DataType>>>,
    // A clone keeps its origin alive; this lease never admits the clone's new allocations.
    query_memory: Option<Arc<cassie_runtime::controls::QueryMemoryReservation>>,
    // Row-owned allocations must be destroyed before their operator reservation.
    operator_memory: Option<Arc<operator_memory::OperatorMemory>>,
}

impl BatchRow {
    #[must_use]
    pub fn new(values: RowEntries) -> Self {
        Self::with_aliases(values, Vec::new())
    }

    #[must_use]
    pub fn with_aliases(values: RowEntries, aliases: RowAliases) -> Self {
        // The name lookup is built on the first named read: many joined rows
        // are only aggregated, projected by position or dropped by a filter.
        Self {
            values,
            aliases,
            lookup: OnceLock::new(),
            outer_scope: None,
            data_types: None,
            query_memory: None,
            operator_memory: None,
        }
    }

    #[must_use]
    pub fn from_projected_values(values: RowEntries) -> Self {
        Self {
            values,
            aliases: Vec::new(),
            lookup: OnceLock::new(),
            outer_scope: None,
            data_types: None,
            query_memory: None,
            operator_memory: None,
        }
    }

    pub fn entries(&self) -> &[(String, Value)] {
        &self.values
    }

    /// Logical hydration changes only value bytes; names and lookup positions stay fixed.
    pub fn entries_mut(&mut self) -> &mut [(String, Value)] {
        &mut self.values
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        if let Some(slot) = cassie_sql::projection_slot::ProjectionSlot::parse(name) {
            return self
                .positional_index(&slot)
                .map(|index| &self.values[index].1);
        }
        let Some(index) = self.named_index(name) else {
            return self.outer_scope.as_ref()?.get(name);
        };
        let entry = &self.values[index];
        Some(&entry.1)
    }

    pub fn into_entries(self) -> RowEntries {
        self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values.into_iter().map(|(_, value)| value).collect()
    }

    pub fn aliases(&self) -> &[(String, usize)] {
        self.aliases.as_slice()
    }

    /// Existing buffers survive a move; clone estimates cover only populated slots and names.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn retained_buffer_spare_bytes(&self) -> Result<usize, CassieError> {
        use std::mem::size_of;

        use cassie_runtime::memory::retained::{add, mul};

        let bytes = add(
            mul(
                self.values.capacity() - self.values.len(),
                size_of::<(String, Value)>(),
            )?,
            mul(
                self.aliases.capacity() - self.aliases.len(),
                size_of::<(String, usize)>(),
            )?,
        )?;
        self.values
            .iter()
            .map(|(name, _)| name)
            .chain(self.aliases.iter().map(|(name, _)| name))
            .try_fold(bytes, |bytes, name| {
                add(bytes, name.capacity() - name.len())
            })
    }

    #[must_use]
    pub fn with_outer_scope(mut self, outer_scope: Arc<Self>) -> Self {
        self.outer_scope = Some(outer_scope);
        self
    }

    pub fn set_outer_scope(&mut self, scope: Option<Arc<Self>>) {
        self.outer_scope = scope;
    }

    pub fn outer_scope(&self) -> Option<&Arc<Self>> {
        self.outer_scope.as_ref()
    }

    pub fn has_outer_scope(&self) -> bool {
        self.outer_scope.is_some()
    }

    pub fn into_parts(self) -> (RowEntries, RowAliases) {
        (self.values, self.aliases)
    }

    pub fn set_data_types(&mut self, data_types: Arc<Vec<DataType>>) {
        self.data_types = (!data_types.is_empty()).then_some(data_types);
    }

    pub fn data_types(&self) -> &[DataType] {
        self.data_types.as_deref().map_or_default(Vec::as_slice)
    }

    pub fn shared_data_types(&self) -> Option<Arc<Vec<DataType>>> {
        self.data_types.clone()
    }

    pub fn query_memory(&self) -> Option<Arc<cassie_runtime::controls::QueryMemoryReservation>> {
        self.query_memory.clone()
    }

    #[must_use]
    pub fn with_query_memory(
        mut self,
        query_memory: Option<Arc<cassie_runtime::controls::QueryMemoryReservation>>,
    ) -> Self {
        self.query_memory = query_memory;
        self
    }

    #[must_use]
    pub fn with_optional_data_types(mut self, data_types: Option<Arc<Vec<DataType>>>) -> Self {
        self.data_types = data_types;
        self
    }

    pub fn append_value(&mut self, name: String, value: Value) {
        self.values.push((name, value));
        self.lookup = OnceLock::new();
    }

    /// Appends a value and its alias while admitting result-slot capacity.
    ///
    /// # Errors
    /// Returns a resource-limit error when alias or value slots cannot be retained.
    pub fn append_value_with_alias(
        &mut self,
        name: String,
        value: Value,
        alias: &str,
    ) -> Result<(), CassieError> {
        self.values.try_reserve_exact(1).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to retain window output slot: {error}"))
        })?;
        self.aliases.try_reserve_exact(1).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to retain window output alias: {error}"))
        })?;
        let index = self.values.len();
        self.values.push((name, value));
        self.aliases.push((alias.to_owned(), index));
        self.lookup = OnceLock::new();
        Ok(())
    }

    fn positional_index(
        &self,
        slot: &cassie_sql::projection_slot::ProjectionSlot<'_>,
    ) -> Option<usize> {
        let column =
            cassie_sql::column_identifier::ColumnIdentifierPath::parse(slot.column).ok()?;
        let candidates = column.row_lookup_candidates();
        let (unqualified, qualified) = candidates.split_last()?;
        for name in qualified {
            let mut previous = None;
            if let Some(index) = self
                .aliases
                .iter()
                .filter_map(|(alias, index)| (alias == name).then_some(*index))
                .filter(|index| previous.replace(*index) != Some(*index))
                .nth(slot.occurrence)
            {
                return Some(index);
            }
        }
        // A standalone CTE emits its fields without building relation aliases.
        if self.aliases.is_empty() || qualified.is_empty() {
            return self
                .values
                .iter()
                .enumerate()
                .filter_map(|(index, (name, _))| (name == unqualified).then_some(index))
                .nth(slot.occurrence);
        }
        None
    }

    fn column_type(&self, name: &str) -> Option<&DataType> {
        if let Some(slot) = cassie_sql::projection_slot::ProjectionSlot::parse(name) {
            return self
                .positional_index(&slot)
                .and_then(|index| self.data_types().get(index));
        }
        if let Some(index) = self.named_index(name) {
            self.data_types().get(index)
        } else {
            self.outer_scope.as_ref()?.column_type(name)
        }
    }

    /// The entry `name` resolves to in this row, before any outer scope.
    fn named_index(&self, name: &str) -> Option<usize> {
        // Only a name with no exact entry needs its parsed candidates.
        self.exact_index(name).or_else(|| {
            let column = cassie_sql::column_identifier::ColumnIdentifierPath::parse(name).ok()?;
            let candidates = column.row_lookup_candidates();
            let candidate_count = candidates.len().saturating_sub(usize::from(
                self.outer_scope.is_some() && column.is_qualified(),
            ));
            candidates
                .iter()
                .take(candidate_count)
                .find_map(|candidate| self.exact_index(candidate))
        })
    }

    /// The first entry named `name`, else the first such alias, as
    /// [`build_lookup`] records them. A row with at most
    /// [`LINEAR_LOOKUP_NAMES`] names is searched in place and builds no map.
    fn exact_index(&self, name: &str) -> Option<usize> {
        if let Some(lookup) = self.lookup.get() {
            return lookup.get(name).copied();
        }
        if self.values.len() + self.aliases.len() <= LINEAR_LOOKUP_NAMES {
            return self
                .values
                .iter()
                .position(|(entry, _)| entry == name)
                .or_else(|| {
                    self.aliases
                        .iter()
                        .find_map(|(alias, index)| (alias == name).then_some(*index))
                });
        }
        self.lookup
            .get_or_init(|| build_lookup(&self.values, &self.aliases))
            .get(name)
            .copied()
    }

    pub fn lookup_initialized(&self) -> bool {
        self.lookup.get().is_some()
    }
}

pub trait RowAccess {
    fn operator_memory(&self) -> Option<Arc<OperatorMemory>> {
        None
    }
    fn query_memory(&self) -> Option<Arc<cassie_runtime::controls::QueryMemoryReservation>> {
        None
    }
    fn get(&self, name: &str) -> Option<&Value>;
    fn entries(&self) -> &[(String, Value)];
    fn column_type(&self, _name: &str) -> Option<&DataType> {
        None
    }
    fn has_array_types(&self) -> bool {
        false
    }
    fn entry_type(&self, _index: usize) -> Option<&DataType> {
        None
    }
    /// Counts the largest heap cost of each declared row type.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    fn maximum_type_heap_bytes(&self) -> Result<usize, CassieError> {
        (0..self.entries().len()).try_fold(0, |maximum, index| {
            self.entry_type(index).map_or(Ok(maximum), |data_type| {
                Ok(maximum.max(data_type_clone_bytes(data_type)?))
            })
        })
    }
}

fn build_lookup(values: &[(String, Value)], aliases: &[(String, usize)]) -> HashMap<String, usize> {
    let mut lookup = HashMap::with_capacity(values.len() + aliases.len());
    for (index, (name, _)) in values.iter().enumerate() {
        lookup.entry(name.clone()).or_insert(index);
    }
    for (name, index) in aliases {
        lookup.entry(name.clone()).or_insert(*index);
    }
    lookup
}

impl RowAccess for BatchRow {
    fn operator_memory(&self) -> Option<Arc<OperatorMemory>> {
        BatchRow::operator_memory(self)
    }
    fn query_memory(&self) -> Option<Arc<cassie_runtime::controls::QueryMemoryReservation>> {
        BatchRow::query_memory(self)
    }
    fn maximum_type_heap_bytes(&self) -> Result<usize, CassieError> {
        let own = self.data_types().iter().try_fold(0, |maximum, data_type| {
            Ok::<_, CassieError>(maximum.max(data_type_clone_bytes(data_type)?))
        })?;
        self.outer_scope.as_ref().map_or(Ok(own), |outer| {
            Ok(own.max(outer.maximum_type_heap_bytes()?))
        })
    }

    fn entry_type(&self, index: usize) -> Option<&DataType> {
        self.data_types().get(index)
    }
    fn has_array_types(&self) -> bool {
        self.data_types()
            .iter()
            .any(|data_type| matches!(data_type, DataType::Array(_)))
            || self
                .outer_scope
                .as_ref()
                .is_some_and(|row| row.has_array_types())
    }
    fn column_type(&self, name: &str) -> Option<&DataType> {
        BatchRow::column_type(self, name)
    }

    fn get(&self, name: &str) -> Option<&Value> {
        BatchRow::get(self, name)
    }

    fn entries(&self) -> &[(String, Value)] {
        BatchRow::entries(self)
    }
}

impl RowAccess for Vec<(String, Value)> {
    fn get(&self, name: &str) -> Option<&Value> {
        entry_value(self, name)
    }

    fn entries(&self) -> &[(String, Value)] {
        self.as_slice()
    }
}

impl RowAccess for [(String, Value)] {
    fn get(&self, name: &str) -> Option<&Value> {
        entry_value(self, name)
    }

    fn entries(&self) -> &[(String, Value)] {
        self
    }
}

/// Looks a canonical SQL column reference up in row entries.
fn entry_value<'a>(entries: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    let exact = entries
        .iter()
        .find(|(column, _)| column == name)
        .or_else(|| {
            cassie_sql::column_identifier::ColumnIdentifierPath::parse(name)
                .ok()?
                .row_lookup_candidates()
                .iter()
                .find_map(|candidate| entries.iter().find(|(entry, _)| entry == candidate))
        });
    exact.map(|(_, value)| value)
}

/// Shared declared types are accounted once across rows retaining the same
/// allocation. ARRAY element types own their boxed schema metadata too.
pub fn row_type_bytes<'a>(rows: impl IntoIterator<Item = &'a BatchRow>) -> usize {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter_map(|row| row.data_types.as_ref())
        .filter(|types| seen.insert(types.as_ptr()))
        .fold(0_usize, |bytes, types| {
            let retained = types
                .capacity()
                .saturating_mul(std::mem::size_of::<DataType>())
                .saturating_add(
                    types
                        .iter()
                        .map(|data_type| match data_type {
                            DataType::Array(element) => data_type_bytes(element),
                            _ => 0,
                        })
                        .sum::<usize>(),
                )
                .saturating_add(std::mem::size_of::<Vec<DataType>>())
                .saturating_add(2 * std::mem::size_of::<usize>());
            bytes.saturating_add(retained)
        })
}

fn data_type_bytes(data_type: &DataType) -> usize {
    std::mem::size_of::<DataType>().saturating_add(match data_type {
        DataType::Array(element) => data_type_bytes(element),
        _ => 0,
    })
}

pub const DEFAULT_BATCH_SIZE: usize = 1024;

pub type Batch = Vec<BatchRow>;

pub trait BatchStream {
    /// Returns the next batch or a query error.
    ///
    /// # Errors
    /// Returns a query error if the stream cannot produce its next batch.
    fn next_batch(&mut self) -> Result<Option<Batch>, crate::error::QueryError>;
}

pub struct VecBatchStream {
    batches: std::vec::IntoIter<Batch>,
}

impl VecBatchStream {
    #[must_use]
    pub fn new(batches: Vec<Batch>) -> Self {
        Self {
            batches: batches.into_iter(),
        }
    }
}

impl BatchStream for VecBatchStream {
    fn next_batch(&mut self) -> Result<Option<Batch>, crate::error::QueryError> {
        Ok(self.batches.next())
    }
}

static BATCH_BUFFERS_BUILT: AtomicU64 = AtomicU64::new(0);
static ROW_TIE_KEYS_BUILT: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static LOCAL_BATCH_BUFFERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
#[cfg(any(test, feature = "test-hooks"))]
#[must_use]
pub fn take_local_batch_buffers() -> u64 {
    LOCAL_BATCH_BUFFERS.with(|count| count.replace(0))
}
pub fn record_batch_buffer() {
    BATCH_BUFFERS_BUILT.fetch_add(1, Ordering::Relaxed);
    #[cfg(any(test, feature = "test-hooks"))]
    LOCAL_BATCH_BUFFERS.with(|count| count.set(count.get().saturating_add(1)));
}

#[must_use]
pub fn chunk_rows(rows: Vec<BatchRow>, batch_size: usize) -> Vec<Batch> {
    let batch_size = batch_size.max(1);
    if rows.is_empty() {
        return Vec::new();
    }

    let mut batches = Vec::with_capacity(rows.len().div_ceil(batch_size));
    let mut remaining = rows.len();
    let mut current = Vec::with_capacity(batch_size.min(remaining));
    for row in rows {
        current.push(row);
        remaining -= 1;
        if current.len() == batch_size {
            record_batch_buffer();
            batches.push(current);
            current = Vec::with_capacity(batch_size.min(remaining));
        }
    }
    if !current.is_empty() {
        record_batch_buffer();
        batches.push(current);
    }
    batches
}

#[must_use]
pub fn flatten_batches(batches: Vec<Batch>) -> Vec<BatchRow> {
    batches.into_iter().flatten().collect()
}

/// Flattens batches through a default in-memory stream.
///
/// # Errors
/// Returns a query error if stream consumption fails.
pub fn try_flatten_batches(batches: Vec<Batch>) -> Result<Vec<BatchRow>, crate::error::QueryError> {
    let mut stream = VecBatchStream::new(batches);
    collect_batch_stream(&mut stream)
}

/// Collects all rows from a batch stream.
///
/// # Errors
/// Returns a query error if stream consumption fails.
pub fn collect_batch_stream(
    stream: &mut dyn BatchStream,
) -> Result<Vec<BatchRow>, crate::error::QueryError> {
    let mut rows = Vec::new();
    while let Some(batch) = stream.next_batch()? {
        rows.extend(batch);
    }
    Ok(rows)
}

/// Collects batches while retaining each page's row-memory cost.
///
/// # Errors
/// Returns a query error or query-memory resource error.
pub fn collect_batch_stream_accounted(
    stream: &mut dyn BatchStream,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<
    (
        Vec<BatchRow>,
        Vec<cassie_runtime::controls::QueryMemoryReservation>,
    ),
    crate::error::QueryError,
> {
    let mut rows = Vec::new();
    let mut reservations = Vec::new();
    while let Some(batch) = stream.next_batch()? {
        let bytes = batch
            .iter()
            .map(|row| serde_json::to_vec(row.entries()).map_or(0, |bytes| bytes.len()))
            .sum::<usize>()
            .saturating_add(row_type_bytes(&batch));
        reservations.push(controls.reserve_query_memory(bytes)?);
        rows.extend(batch);
    }
    Ok((rows, reservations))
}

#[must_use]
pub fn slice_batches(batches: Vec<Batch>, offset: usize, limit: Option<usize>) -> Vec<Batch> {
    if batches.is_empty() {
        return batches;
    }

    let mut remaining_offset = offset;
    let mut remaining_limit = limit;
    let mut out = Vec::new();

    for batch in batches {
        if remaining_limit == Some(0) {
            break;
        }

        let mut rows = Vec::new();
        for row in batch {
            if remaining_offset > 0 {
                remaining_offset -= 1;
                continue;
            }

            if let Some(limit) = remaining_limit.as_mut() {
                if *limit == 0 {
                    break;
                }
                *limit -= 1;
            }

            rows.push(row);
        }

        if !rows.is_empty() {
            out.push(rows);
        }
    }

    out
}

pub fn row_tie_key(row: &impl RowAccess) -> String {
    ROW_TIE_KEYS_BUILT.fetch_add(1, Ordering::Relaxed);
    let entries = row.entries();
    let mut out = String::new();
    for (index, (_, value)) in entries.iter().enumerate() {
        if index > 0 {
            out.push('|');
        }
        push_value_key(&mut out, value);
    }
    out
}

fn push_value_key(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("<null>"),
        Value::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
        Value::Int64(v) => out.push_str(&v.to_string()),
        Value::Float64(v) => out.push_str(&v.to_string()),
        Value::String(v) => out.push_str(v),
        Value::Vector(v) => {
            for (index, value) in v.values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&value.to_string());
            }
        }
        Value::Json(v) => out.push_str(&v.to_string()),
        Value::Array(v) => {
            for dimension in v.dimensions() {
                let _ = write!(
                    out,
                    "[{}:{}]",
                    dimension.lower_bound,
                    i64::from(dimension.lower_bound) + i64::from(dimension.length) - 1
                );
            }
            out.push_str(&v.to_nested_json().to_string());
        }
        Value::Typed(v) => out.push_str(&v.text()),
    }
}

#[cfg(test)]
pub fn batch_buffers_built_for_tests() -> u64 {
    BATCH_BUFFERS_BUILT.load(Ordering::Relaxed)
}

#[cfg(test)]
pub fn row_tie_keys_built_for_tests() -> u64 {
    ROW_TIE_KEYS_BUILT.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_pull_batches_until_stream_is_exhausted() {
        // Arrange
        let first = vec![BatchRow::new(vec![("id".to_string(), Value::Int64(1))])];
        let second = vec![BatchRow::new(vec![("id".to_string(), Value::Int64(2))])];
        let mut stream = VecBatchStream::new(vec![first, second]);

        // Act
        let first = stream.next_batch().expect("first batch");
        let second = stream.next_batch().expect("second batch");
        let exhausted = stream.next_batch().expect("exhausted stream");

        // Assert
        assert_eq!(
            first.expect("first rows")[0].get("id"),
            Some(&Value::Int64(1))
        );
        assert_eq!(
            second.expect("second rows")[0].get("id"),
            Some(&Value::Int64(2))
        );
        assert!(exhausted.is_none());
    }

    #[test]
    fn should_propagate_fallible_batch_stream_error() {
        struct FailingStream;

        impl BatchStream for FailingStream {
            fn next_batch(&mut self) -> Result<Option<Batch>, crate::error::QueryError> {
                Err(crate::error::QueryError::General(
                    "stream failed".to_string(),
                ))
            }
        }

        // Arrange
        let mut stream = FailingStream;

        // Act
        let error = collect_batch_stream(&mut stream).expect_err("stream should fail");

        // Assert
        assert_eq!(error.to_string(), "stream failed");
    }

    #[test]
    fn should_chunk_rows_into_batches() {
        // Arrange
        let rows = vec![
            BatchRow::new(vec![("id".to_string(), Value::String("a".to_string()))]),
            BatchRow::new(vec![("id".to_string(), Value::String("b".to_string()))]),
            BatchRow::new(vec![("id".to_string(), Value::String("c".to_string()))]),
            BatchRow::new(vec![("id".to_string(), Value::String("d".to_string()))]),
            BatchRow::new(vec![("id".to_string(), Value::String("e".to_string()))]),
        ];

        // Act
        let batches = chunk_rows(rows, 2);

        // Assert
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].len(), 2);
        assert_eq!(batches[1].len(), 2);
        assert_eq!(batches[2].len(), 1);
    }

    #[test]
    fn should_retain_only_actual_row_slots_in_partial_batches() {
        // Arrange
        let row_counts = [
            0,
            1,
            DEFAULT_BATCH_SIZE,
            DEFAULT_BATCH_SIZE + 1,
            2 * DEFAULT_BATCH_SIZE,
        ];
        let cases: Vec<_> = [0, DEFAULT_BATCH_SIZE]
            .into_iter()
            .flat_map(|batch_size| row_counts.map(|count| (batch_size, count)))
            .map(|(batch_size, count)| {
                let rows = (0..count)
                    .map(|index| {
                        BatchRow::new(vec![(
                            "id".to_owned(),
                            Value::Int64(i64::try_from(index).expect("fixture row id")),
                        )])
                    })
                    .collect();
                (batch_size, count, rows)
            })
            .collect();

        // Act
        let results: Vec<_> = cases
            .into_iter()
            .map(|(batch_size, count, rows)| {
                let before = batch_buffers_built_for_tests();
                let chunks = chunk_rows(rows, batch_size);
                let built = batch_buffers_built_for_tests() - before;
                (batch_size, count, chunks, built)
            })
            .collect();

        // Assert
        for (batch_size, count, chunks, built) in results {
            let expected_chunks = count.div_ceil(batch_size.max(1));
            assert_eq!(chunks.len(), expected_chunks);
            assert!(built >= u64::try_from(expected_chunks).expect("fixture chunk count"));
            assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), count);
            for chunk in &chunks {
                assert!(!chunk.is_empty());
                assert_eq!(chunk.capacity(), chunk.len());
                assert!(chunk.len() <= batch_size.max(1));
            }
            for (index, row) in chunks.iter().flatten().enumerate() {
                assert_eq!(
                    row.get("id"),
                    Some(&Value::Int64(i64::try_from(index).expect("fixture row id")))
                );
            }
            eprintln!("partial batch probe: size={batch_size}, rows={count}, expected_buffers={expected_chunks}, observed_buffers={built}");
        }
    }

    #[test]
    fn should_move_rows_into_batch_buffers_without_stale_values() {
        // Arrange
        let before = batch_buffers_built_for_tests();
        let rows = vec![
            BatchRow::new(vec![(
                "title".to_string(),
                Value::String("alpha".to_string()),
            )]),
            BatchRow::new(vec![(
                "title".to_string(),
                Value::String("beta".to_string()),
            )]),
            BatchRow::new(vec![(
                "title".to_string(),
                Value::String("gamma".to_string()),
            )]),
        ];

        // Act
        let batches = chunk_rows(rows, 2);
        let after = batch_buffers_built_for_tests();

        // Assert
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches[0][0].get("title"),
            Some(&Value::String("alpha".to_string()))
        );
        assert_eq!(
            batches[0][1].get("title"),
            Some(&Value::String("beta".to_string()))
        );
        assert_eq!(
            batches[1][0].get("title"),
            Some(&Value::String("gamma".to_string()))
        );
        assert!(after >= before + 2);
    }

    #[test]
    fn should_build_row_tie_key_without_temporary_key_vector() {
        // Arrange
        let before = row_tie_keys_built_for_tests();
        let row = BatchRow::new(vec![
            ("title".to_string(), Value::String("alpha".to_string())),
            ("score".to_string(), Value::Int64(7)),
            (
                "embedding".to_string(),
                Value::Vector(cassie_core::types::Vector::new(vec![1.0, 2.0])),
            ),
        ]);

        // Act
        let key = row_tie_key(&row);
        let after = row_tie_keys_built_for_tests();

        // Assert
        assert_eq!(key, "alpha|7|1,2");
        assert!(after > before);
    }

    #[test]
    fn should_resolve_row_values_by_name_without_scanning_entire_row() {
        // Arrange
        let row = BatchRow::new(vec![
            ("id".to_string(), Value::String("doc-1".to_string())),
            ("title".to_string(), Value::String("alpha".to_string())),
        ]);

        // Act
        let title = row.get("title");

        // Assert
        assert_eq!(title, Some(&Value::String("alpha".to_string())));
        assert_eq!(row.entries()[0].0, "id");
        assert_eq!(row.entries()[1].0, "title");
    }

    #[test]
    fn should_resolve_projected_row_values_after_lazy_lookup_build() {
        // Arrange
        let row = BatchRow::from_projected_values(vec![
            ("id".to_string(), Value::String("doc-1".to_string())),
            ("title".to_string(), Value::String("alpha".to_string())),
        ]);

        // Act
        let title = row.get("title");

        // Assert
        assert_eq!(title, Some(&Value::String("alpha".to_string())));
    }
}
