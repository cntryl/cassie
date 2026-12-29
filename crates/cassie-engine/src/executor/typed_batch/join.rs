//! Finite INNER/LEFT typed payload hash join with bounded match batches.
use crate::types::semantic_index::KeyedMap;
use std::mem::size_of;
use std::sync::Arc;

use super::column::IntegerProbe;
use super::{
    check_controls, check_lane_controls, invalid, owner_bytes, Column, QueryError, TypedBatch,
};
use crate::executor::semantic::SemanticValue;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, hash_table_bytes, mul};

type Semantic = KeyedMap<SemanticValue, (usize, usize)>;
/// Integer keys hash with a fast, per-process seeded hasher: `SipHash` cost a
/// large share of every probe, and the seed keeps planted collisions out.
type Integers = std::collections::HashMap<i64, (usize, usize), foldhash::fast::RandomState>;

#[cfg(test)]
thread_local! {
    static BUILD_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Each distinct build key's first and last lane; `next` chains the rest.
enum Index {
    Semantic(Semantic),
    /// Integer build keys compared exactly with NULL never equal: an integer
    /// probe key finds its lanes without building a semantic key.
    Integer(Integers),
}

#[derive(Clone, Copy)]
enum NullEquality {
    Distinct,
    NotDistinct,
}

pub(crate) struct HashJoin<'a> {
    build: HashJoinBuild<'a>,
    probe: ProbeContext<'a>,
}

/// Retained dimension-side hash state reusable by successive fact batches.
pub(crate) struct HashJoinBuild<'a> {
    right: &'a TypedBatch,
    right_key: usize,
    domain: NumericComparisonDomain,
    null_equality: NullEquality,
    controls: QueryExecutionControls,
    build: Index,
    /// The semantic index of an integer build, made on the first probe whose
    /// key is not an integer.
    semantic: std::cell::OnceCell<(Semantic, QueryMemoryReservation)>,
    next: Vec<Option<usize>>,
    build_rows: usize,
    _memory: QueryMemoryReservation,
}

#[derive(Default)]
pub(crate) struct ProbeCursor {
    left_lane: usize,
    right_lane: Option<usize>,
    probing: bool,
    matched: bool,
}

impl ProbeCursor {
    /// A lane already being expanded has demanded its key, even if the
    /// duplicate chain crosses an output boundary.
    fn heads(&self) -> usize {
        self.left_lane + usize::from(self.probing)
    }
}

struct ProbeContext<'a> {
    left: &'a TypedBatch,
    left_key: usize,
    integer: Option<IntegerProbe<'a>>,
    outer: bool,
    batch_size: usize,
    cursor: ProbeCursor,
}

impl<'a> ProbeContext<'a> {
    fn new(
        left: &'a TypedBatch,
        left_key: usize,
        outer: bool,
        batch_size: usize,
        build: &Index,
    ) -> Self {
        let integer = match build {
            Index::Integer(_) => left
                .columns
                .get()
                .get(left_key)
                .and_then(|column| column.integer_probe(left.selected_positions())),
            Index::Semantic(_) => None,
        };
        Self {
            left,
            left_key,
            integer,
            outer,
            batch_size: batch_size.max(1),
            cursor: ProbeCursor::default(),
        }
    }
}

pub(crate) struct HashJoinProbe<'build, 'dimension> {
    build: &'build HashJoinBuild<'dimension>,
    probe: ProbeContext<'build>,
}

pub(crate) struct MatchBatch {
    pub(crate) batch: TypedBatch,
    pub(crate) left: Vec<usize>,
    pub(crate) right: Vec<Option<usize>>,
    _memory: QueryMemoryReservation,
}

impl<'a> HashJoin<'a> {
    pub(crate) fn new(
        controls: &QueryExecutionControls,
        left: &'a TypedBatch,
        right: &'a TypedBatch,
        keys: (usize, usize, NumericComparisonDomain, bool),
        outer: bool,
        batch_size: usize,
        build_probe: impl Fn(usize) -> Result<(), QueryError>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        if !supports_keys(left, right, (keys.0, keys.1)) {
            return Err(invalid("unsupported typed join key domains"));
        }
        let build = HashJoinBuild::new(controls, right, keys.1, keys.2, keys.3, build_probe)?;
        let probe = ProbeContext::new(left, keys.0, outer, batch_size, &build.build);
        Ok(Self { build, probe })
    }

    pub(crate) const fn build_rows(&self) -> usize {
        self.build.build_rows
    }

    pub(crate) fn next_batch(
        &mut self,
        remaining: usize,
    ) -> Result<Option<MatchBatch>, QueryError> {
        self.next_batch_with_probe(remaining, || {})
    }

    pub(crate) fn next_batch_with_probe(
        &mut self,
        remaining: usize,
        probe: impl Fn(),
    ) -> Result<Option<MatchBatch>, QueryError> {
        self.build.next_batch(&mut self.probe, remaining, probe)
    }
}

impl<'a> HashJoinBuild<'a> {
    pub(crate) fn new(
        controls: &QueryExecutionControls,
        right: &'a TypedBatch,
        right_key: usize,
        domain: NumericComparisonDomain,
        nulls_equal: bool,
        build_probe: impl Fn(usize) -> Result<(), QueryError>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        let null_equality = if nulls_equal {
            NullEquality::NotDistinct
        } else {
            NullEquality::Distinct
        };
        if !supports_build_key(right, right_key) {
            return Err(invalid("unsupported typed join build key domain"));
        }
        // One key is normalized at a time. This live scratch reservation also
        // covers temporary FLOAT8 integer formatting before the inline semantic key.
        let bytes = add(64, mul(right.len(), size_of::<Option<usize>>())?)?;
        let mut memory = controls.reserve_query_memory(bytes)?;
        let integer = domain == NumericComparisonDomain::Exact
            && matches!(null_equality, NullEquality::Distinct)
            && right.schema().get(right_key).is_some_and(|(_, data_type)| {
                matches!(
                    data_type,
                    DataType::SmallInt | DataType::Int | DataType::BigInt
                )
            });
        let mut next = Vec::new();
        next.try_reserve_exact(right.len())
            .map_err(|error| allocation_error(&error))?;
        next.resize(right.len(), None);
        let mut build_rows = 0;
        let (build, memory) = if integer {
            memory.try_grow(hash_table_bytes::<(i64, (usize, usize))>(right.len())?)?;
            let mut map = Integers::default();
            map.try_reserve(right.len())
                .map_err(|error| allocation_error(&error))?;
            let keys = right.columns.get()[right_key].integer_probe(right.selected_positions());
            for lane in 0..right.len() {
                check_lane_controls(controls, lane)?;
                build_probe(lane)?;
                check_lane_controls(controls, lane.saturating_add(1))?;
                let key = if let Some(keys) = &keys {
                    keys.key(lane)
                } else {
                    #[cfg(test)]
                    BUILD_CELLS.with(|count| count.set(count.get() + 1));
                    integer_key(right.cell(right_key, lane)?)
                };
                if let Some(key) = key {
                    build_rows += 1;
                    map.entry(key)
                        .and_modify(|(_, tail)| {
                            next[*tail] = Some(lane);
                            *tail = lane;
                        })
                        .or_insert((lane, lane));
                }
            }
            (Index::Integer(map), memory)
        } else {
            let mut build = Semantic::with_prepaid_capacity(controls, right.len())?;
            for lane in 0..right.len() {
                check_lane_controls(controls, lane)?;
                build_probe(lane)?;
                check_lane_controls(controls, lane.saturating_add(1))?;
                if let Some(key) = key(right.cell(right_key, lane)?, domain, null_equality)? {
                    build_rows += 1;
                    if let Some((_, tail)) = build.get_mut(&key) {
                        next[*tail] = Some(lane);
                        *tail = lane;
                    } else {
                        build.insert(key, (lane, lane))?;
                    }
                }
            }
            (Index::Semantic(build), memory)
        };
        Ok(Self {
            right,
            right_key,
            domain,
            null_equality,
            controls: controls.clone(),
            build,
            semantic: std::cell::OnceCell::new(),
            next,
            build_rows,
            _memory: memory,
        })
    }

    pub(crate) const fn build_rows(&self) -> usize {
        self.build_rows
    }

    /// The first build lane whose key equals the probe `cell`.
    fn head(&self, cell: super::Cell<'_>) -> Result<Option<usize>, QueryError> {
        let semantic = match &self.build {
            Index::Semantic(build) => build,
            Index::Integer(build) => {
                if let Some(key) = integer_key(cell) {
                    return Ok(build.get(&key).map(|(head, _)| *head));
                }
                if matches!(cell, super::Cell::Null | super::Cell::Scalar(Value::Null)) {
                    return Ok(None);
                }
                self.semantic_index()?
            }
        };
        Ok(key(cell, self.domain, self.null_equality)?
            .and_then(|key| semantic.get(&key).map(|(head, _)| *head)))
    }

    fn semantic_index(&self) -> Result<&Semantic, QueryError> {
        if self.semantic.get().is_none() {
            let memory = self.controls.reserve_query_memory(0)?;
            let mut build = Semantic::with_prepaid_capacity(&self.controls, self.right.len())?;
            for lane in 0..self.right.len() {
                check_lane_controls(&self.controls, lane)?;
                let cell = self.right.cell(self.right_key, lane)?;
                if let Some(key) = key(cell, self.domain, self.null_equality)? {
                    if build.get(&key).is_none() {
                        build.insert(key, (lane, lane))?;
                    }
                }
            }
            self.semantic.get_or_init(|| (build, memory));
        }
        self.semantic
            .get()
            .map(|(build, _)| build)
            .ok_or_else(|| invalid("typed join semantic index is missing"))
    }

    pub(crate) fn probe_batch<'build>(
        &'build self,
        left: &'build TypedBatch,
        left_key: usize,
        outer: bool,
        batch_size: usize,
    ) -> Result<HashJoinProbe<'build, 'a>, QueryError> {
        check_controls(&self.controls)?;
        if !supports_keys(left, self.right, (left_key, self.right_key)) {
            return Err(invalid("unsupported typed join probe key domain"));
        }
        Ok(HashJoinProbe {
            build: self,
            probe: ProbeContext::new(left, left_key, outer, batch_size, &self.build),
        })
    }

    fn next_batch(
        &self,
        probe_context: &mut ProbeContext<'_>,
        remaining: usize,
        probe: impl Fn(),
    ) -> Result<Option<MatchBatch>, QueryError> {
        check_controls(&self.controls)?;
        let left_batch = probe_context.left;
        let left_len = left_batch.len();
        let left_key = probe_context.left_key;
        let outer = probe_context.outer;
        let batch_size = probe_context.batch_size;
        let cursor = &mut probe_context.cursor;
        if remaining == 0 || cursor.left_lane >= left_len {
            return Ok(None);
        }
        let direct = match (&self.build, &probe_context.integer) {
            (Index::Integer(index), Some(keys)) => Some((index, keys)),
            _ => None,
        };
        let start = cursor.heads();
        let count = batch_size.min(remaining);
        let memory = self.controls.reserve_query_memory(mul(
            count,
            add(size_of::<usize>(), size_of::<Option<usize>>())?,
        )?)?;
        let mut left = Vec::new();
        let mut right = Vec::new();
        left.try_reserve_exact(count)
            .map_err(|error| allocation_error(&error))?;
        right
            .try_reserve_exact(count)
            .map_err(|error| allocation_error(&error))?;
        while left.len() < count && cursor.left_lane < left_len {
            probe();
            check_lane_controls(&self.controls, cursor.left_lane)?;
            if !cursor.probing {
                cursor.right_lane = if let Some((index, keys)) = direct {
                    keys.key(cursor.left_lane)
                        .and_then(|key| index.get(&key).map(|(head, _)| *head))
                } else {
                    self.head(left_batch.cell(left_key, cursor.left_lane)?)?
                };
                cursor.probing = true;
                cursor.matched = cursor.right_lane.is_some();
            }
            if let Some(lane) = cursor.right_lane {
                left.push(cursor.left_lane);
                right.push(Some(lane));
                cursor.right_lane = self.next[lane];
            } else {
                if outer && !cursor.matched {
                    left.push(cursor.left_lane);
                    right.push(None);
                }
                cursor.left_lane += 1;
                cursor.probing = false;
            }
        }
        let output = if left.is_empty() {
            None
        } else {
            let batch = gather_output(&self.controls, left_batch, self.right, &left, &right)?;
            check_controls(&self.controls)?;
            Some(MatchBatch {
                batch,
                left,
                right,
                _memory: memory,
            })
        };
        tracing::trace!(target: "cassie::typed_profile", event = "typed_join_probe_keys",
            direct_integer_heads = if direct.is_some() { cursor.heads() - start } else { 0 },
            cell_heads = if direct.is_none() { cursor.heads() - start } else { 0 },
        );
        Ok(output)
    }
}

impl HashJoinProbe<'_, '_> {
    /// Continue a probe after the caller has released its borrowed left batch
    /// view. The caller must keep the same owned left batch until exhausted.
    pub(crate) fn pull(
        &mut self,
        cursor: &mut ProbeCursor,
        remaining: usize,
    ) -> Result<Option<MatchBatch>, QueryError> {
        self.probe.cursor = std::mem::take(cursor);
        let result = self.next_batch(remaining);
        *cursor = std::mem::take(&mut self.probe.cursor);
        result
    }

    pub(crate) fn next_batch(
        &mut self,
        remaining: usize,
    ) -> Result<Option<MatchBatch>, QueryError> {
        self.next_batch_with_probe(remaining, || {})
    }

    pub(crate) fn next_batch_with_probe(
        &mut self,
        remaining: usize,
        probe: impl Fn(),
    ) -> Result<Option<MatchBatch>, QueryError> {
        self.build.next_batch(&mut self.probe, remaining, probe)
    }
}

pub(crate) fn supports_build_key(right: &TypedBatch, right_key: usize) -> bool {
    right.schema().get(right_key).is_some_and(|(_, data_type)| {
        super::capability::join_keys(data_type, data_type)
            == super::capability::Capability::NativeTyped
    })
}

pub(crate) fn supports_keys(left: &TypedBatch, right: &TypedBatch, keys: (usize, usize)) -> bool {
    let domains = left.schema().get(keys.0).zip(right.schema().get(keys.1));
    domains.is_some_and(|((_, left), (_, right))| {
        super::capability::join_keys(left, right) == super::capability::Capability::NativeTyped
    })
}

pub(super) fn integer_key(cell: super::Cell<'_>) -> Option<i64> {
    match cell {
        super::Cell::Integer(value) | super::Cell::Scalar(&Value::Int64(value)) => Some(value),
        _ => None,
    }
}

fn key(
    cell: super::Cell<'_>,
    domain: NumericComparisonDomain,
    null_equality: NullEquality,
) -> Result<Option<SemanticValue>, QueryError> {
    let value = match cell {
        super::Cell::Null if matches!(null_equality, NullEquality::NotDistinct) => {
            return Ok(Some(SemanticValue::Null));
        }
        super::Cell::Integer(value) => Value::Int64(value),
        super::Cell::Float(value) => Value::Float64(value),
        super::Cell::Boolean(value) => Value::Bool(value),
        super::Cell::Scalar(value @ (Value::Int64(_) | Value::Float64(_) | Value::Bool(_))) => {
            value.clone()
        }
        _ => return Ok(None),
    };
    let value = crate::executor::filter::comparison_key_value(&value, domain)?;
    Ok(Some(SemanticValue::from_value(value.as_ref())))
}

/// A join's logical lanes mapped once into one input batch's physical domain.
/// Scratch charges move with the backing when a direct column retains it.
struct OutputPositions {
    domain: usize,
    scratch: Vec<usize>,
    scratch_memory: Option<QueryMemoryReservation>,
    shared: Option<Arc<Accounted<Vec<usize>>>>,
}

/// Only the preceding compatible run can reuse this map. Both the inner
/// owner and the outer positions stay live and immutable for this output.
struct Composed<'a> {
    inner: &'a Arc<Accounted<Vec<usize>>>,
    parent_len: usize,
    map: Arc<Accounted<Vec<usize>>>,
}

impl<'a> Composed<'a> {
    fn new(
        controls: &QueryExecutionControls,
        inner: &'a Arc<Accounted<Vec<usize>>>,
        parent_len: usize,
        outer: &[usize],
    ) -> Result<Self, QueryError> {
        let bytes = owner_bytes::<Vec<usize>>(mul(outer.len(), size_of::<usize>())?)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut positions = Vec::new();
        positions
            .try_reserve_exact(outer.len())
            .map_err(|error| allocation_error(&error))?;
        for (lane, &index) in outer.iter().enumerate() {
            check_lane_controls(controls, lane)?;
            let position = inner
                .get()
                .get(index)
                .copied()
                .filter(|&position| position < parent_len)
                .ok_or_else(|| invalid("gather code is outside parent domain"))?;
            positions.push(position);
        }
        Ok(Self {
            inner,
            parent_len,
            map: Arc::new(Accounted::from_admitted(positions, memory)),
        })
    }
}

impl OutputPositions {
    fn read(
        controls: &QueryExecutionControls,
        input: &TypedBatch,
        lanes: impl ExactSizeIterator<Item = Option<usize>>,
    ) -> Result<Self, QueryError> {
        let memory = controls.reserve_query_memory(mul(lanes.len(), size_of::<usize>())?)?;
        let mut scratch = Vec::with_capacity(lanes.len());
        for lane in lanes {
            // position checks the logical lane. The batch constructor has
            // already checked every selected position against its domain.
            scratch.push(lane.map_or(Ok(0), |lane| input.position(lane))?);
        }
        Ok(Self {
            domain: input.domain,
            scratch,
            scratch_memory: Some(memory),
            shared: None,
        })
    }

    fn as_slice(&self) -> &[usize] {
        self.shared
            .as_ref()
            .map_or(self.scratch.as_slice(), |owner| owner.get().as_slice())
    }

    fn share_for(&mut self, column: &Column) -> Result<Arc<Accounted<Vec<usize>>>, QueryError> {
        if column.len() != self.domain {
            return Err(invalid("join position map and column domain disagree"));
        }
        if let Some(owner) = &self.shared {
            return Ok(Arc::clone(owner));
        }
        let memory = self
            .scratch_memory
            .as_mut()
            .expect("join position scratch owner");
        memory.try_grow(owner_bytes::<Vec<usize>>(0)?)?;
        let memory = self
            .scratch_memory
            .take()
            .expect("join position scratch owner");
        let owner = Arc::new(Accounted::from_admitted(
            std::mem::take(&mut self.scratch),
            memory,
        ));
        self.shared = Some(Arc::clone(&owner));
        Ok(owner)
    }

    /// Return the view and whether this column copied a new retained map.
    fn gather_left<'a>(
        &mut self,
        controls: &QueryExecutionControls,
        column: &'a Column,
        previous: &mut Option<Composed<'a>>,
    ) -> Result<(Column, bool), QueryError> {
        if self.as_slice().is_empty() {
            return Ok((column.gather(controls, self.as_slice())?, true));
        }
        if let Some((parent, inner)) = column.composable_join_gather() {
            if column.len() != self.domain {
                return Err(invalid("join position map and column domain disagree"));
            }
            if let Some(shared) = previous.as_ref().filter(|shared| {
                shared.parent_len == parent.len() && Arc::ptr_eq(shared.inner, inner)
            }) {
                return Ok((
                    parent.gather_with_join_map(controls, Arc::clone(&shared.map))?,
                    false,
                ));
            }
            let composed = Composed::new(controls, inner, parent.len(), self.as_slice())?;
            let view = parent.gather_with_join_map(controls, Arc::clone(&composed.map))?;
            *previous = Some(composed);
            return Ok((view, true));
        }
        *previous = None;
        if column.can_share_join_gather() {
            Ok((
                column.gather_with_join_map(controls, self.share_for(column)?)?,
                false,
            ))
        } else {
            Ok((column.gather(controls, self.as_slice())?, true))
        }
    }
}

fn gather_output(
    controls: &QueryExecutionControls,
    left: &TypedBatch,
    right: &TypedBatch,
    left_lanes: &[usize],
    right_lanes: &[Option<usize>],
) -> Result<TypedBatch, QueryError> {
    let width = add(left.schema().len(), right.schema().len())?;
    let right_nonempty = right.len() != 0;
    let share_right =
        right_nonempty && !right_lanes.is_empty() && right_lanes.iter().all(Option::is_some);
    let nullable_right = right_nonempty && !share_right;
    let flags_bytes = mul(
        if nullable_right { right_lanes.len() } else { 0 },
        size_of::<bool>(),
    )?;
    let mut bytes = add(
        flags_bytes,
        mul(
            width,
            add(size_of::<Column>(), size_of::<(ColumnName, DataType)>())?,
        )?,
    )?;
    for (name, data_type) in left.schema().iter().chain(right.schema()) {
        bytes = add(bytes, add(name.len(), data_type_clone_bytes(data_type)?)?)?;
    }
    let _memory = controls.reserve_query_memory(bytes)?;
    let mut left_positions =
        OutputPositions::read(controls, left, left_lanes.iter().copied().map(Some))?;
    let mut right_positions = OutputPositions::read(controls, right, right_lanes.iter().copied())?;
    let validity: Vec<bool> = if nullable_right {
        right_lanes.iter().map(Option::is_some).collect()
    } else {
        Vec::new()
    };
    let observe = tracing::enabled!(target: "cassie::typed_profile", tracing::Level::TRACE);
    let mut left_map_copies = 0;
    let mut composed = None;
    let mut columns = Vec::with_capacity(width);
    for (lane, column) in left.columns.get().iter().enumerate() {
        check_lane_controls(controls, lane)?;
        let (view, copied) = left_positions.gather_left(controls, column, &mut composed)?;
        left_map_copies += usize::from(observe && copied);
        columns.push(view);
    }
    for (lane, column) in right.columns.get().iter().enumerate() {
        check_lane_controls(controls, lane)?;
        columns.push(if !right_nonempty {
            Column::constant(controls, column.data_type(), &Value::Null, left_lanes.len())?
        } else if share_right {
            column.dictionary_with_join_map(controls, right_positions.share_for(column)?)?
        } else {
            column.dictionary(controls, right_positions.as_slice(), &validity)?
        });
    }
    let schema = left
        .schema()
        .iter()
        .chain(right.schema())
        .cloned()
        .collect::<Vec<_>>();
    let batch = TypedBatch::from_views(controls, &schema, &columns, left_lanes.len(), None)?;
    if observe {
        let rows = right_lanes.len();
        let matched_rows = right_lanes.iter().filter(|lane| lane.is_some()).count();
        let left_columns = left.schema().len();
        let right_columns = right.schema().len();
        let left_map_owners = left_map_copies + usize::from(left_positions.shared.is_some());
        let right_map_copies = if nullable_right { right_columns } else { 0 };
        let right_map_owners = right_map_copies + usize::from(right_positions.shared.is_some());
        tracing::trace!(target: "cassie::typed_profile", event = "typed_join_output_maps",
            rows, matched_rows, null_extended_rows = rows - matched_rows,
            left_columns, right_columns, left_map_owners, right_map_owners,
            retained_entries_copied = rows.saturating_mul(left_map_copies + right_map_copies),
        );
    }
    Ok(batch)
}

fn allocation_error(error: &std::collections::TryReserveError) -> QueryError {
    cassie_runtime::CassieError::ResourceLimit(format!("unable to retain typed hash join: {error}"))
        .into()
}

#[cfg(test)]
#[path = "join/tests.rs"]
mod tests;
