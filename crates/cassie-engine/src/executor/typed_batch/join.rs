//! Finite INNER/LEFT typed payload hash join with bounded match batches.
use crate::types::semantic_index::KeyedMap;
use std::mem::size_of;

use super::{check_controls, invalid, Column, QueryError, TypedBatch};
use crate::executor::retained_memory::{add, data_type_clone_bytes, mul};
use crate::executor::semantic::SemanticValue;
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::{DataType, Value};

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
    build: KeyedMap<SemanticValue, (usize, usize)>,
    next: Vec<Option<usize>>,
    build_rows: usize,
    _memory: QueryMemoryReservation,
}

struct ProbeCursor {
    left_lane: usize,
    right_lane: Option<usize>,
    probing: bool,
    matched: bool,
}

struct ProbeContext<'a> {
    left: &'a TypedBatch,
    left_key: usize,
    outer: bool,
    batch_size: usize,
    cursor: ProbeCursor,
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
        Ok(Self {
            build,
            probe: ProbeContext {
                left,
                left_key: keys.0,
                outer,
                batch_size: batch_size.max(1),
                cursor: ProbeCursor::default(),
            },
        })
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
        let memory = controls.reserve_query_memory(bytes)?;
        let mut build = KeyedMap::<SemanticValue, (usize, usize)>::with_prepaid_capacity(
            controls,
            right.len(),
        )?;
        let mut next = Vec::new();
        next.try_reserve_exact(right.len())
            .map_err(|error| allocation_error(&error))?;
        next.resize(right.len(), None);
        let mut build_rows = 0;
        for lane in 0..right.len() {
            check_controls(controls)?;
            build_probe(lane)?;
            check_controls(controls)?;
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
        Ok(Self {
            right,
            right_key,
            domain,
            null_equality,
            controls: controls.clone(),
            build,
            next,
            build_rows,
            _memory: memory,
        })
    }

    pub(crate) const fn build_rows(&self) -> usize {
        self.build_rows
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
            probe: ProbeContext {
                left,
                left_key,
                outer,
                batch_size: batch_size.max(1),
                cursor: ProbeCursor::default(),
            },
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
        let left_key = probe_context.left_key;
        let outer = probe_context.outer;
        let batch_size = probe_context.batch_size;
        let cursor = &mut probe_context.cursor;
        if remaining == 0 || cursor.left_lane >= left_batch.len() {
            return Ok(None);
        }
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
        while left.len() < count && cursor.left_lane < left_batch.len() {
            probe();
            check_controls(&self.controls)?;
            if !cursor.probing {
                cursor.right_lane = key(
                    left_batch.cell(left_key, cursor.left_lane)?,
                    self.domain,
                    self.null_equality,
                )?
                .and_then(|key| self.build.get(&key).map(|(head, _)| *head));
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
        if left.is_empty() {
            return Ok(None);
        }
        let batch = gather_output(&self.controls, left_batch, self.right, &left, &right)?;
        check_controls(&self.controls)?;
        Ok(Some(MatchBatch {
            batch,
            left,
            right,
            _memory: memory,
        }))
    }
}

impl HashJoinProbe<'_, '_> {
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

impl Default for ProbeCursor {
    fn default() -> Self {
        Self {
            left_lane: 0,
            right_lane: None,
            probing: false,
            matched: false,
        }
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

fn gather_output(
    controls: &QueryExecutionControls,
    left: &TypedBatch,
    right: &TypedBatch,
    left_lanes: &[usize],
    right_lanes: &[Option<usize>],
) -> Result<TypedBatch, QueryError> {
    let width = add(left.schema().len(), right.schema().len())?;
    let maps = mul(
        left_lanes.len(),
        add(2 * size_of::<usize>(), size_of::<bool>())?,
    )?;
    let mut bytes = add(
        maps,
        mul(
            width,
            add(size_of::<Column>(), size_of::<(String, DataType)>())?,
        )?,
    )?;
    for (name, data_type) in left.schema().iter().chain(right.schema()) {
        bytes = add(bytes, add(name.len(), data_type_clone_bytes(data_type)?)?)?;
    }
    let _memory = controls.reserve_query_memory(bytes)?;
    let mut left_positions = Vec::with_capacity(left_lanes.len());
    let mut right_positions = Vec::with_capacity(right_lanes.len());
    let mut validity = Vec::with_capacity(right_lanes.len());
    for lane in left_lanes {
        left_positions.push(left.position(*lane)?);
    }
    for lane in right_lanes {
        right_positions.push(lane.map_or(Ok(0), |lane| right.position(lane))?);
        validity.push(lane.is_some());
    }
    let mut columns = Vec::with_capacity(width);
    for column in left.columns.get() {
        check_controls(controls)?;
        columns.push(column.gather(controls, &left_positions)?);
    }
    for column in right.columns.get() {
        check_controls(controls)?;
        columns.push(if right.len() == 0 {
            Column::constant(controls, column.data_type(), &Value::Null, left_lanes.len())?
        } else {
            column.dictionary(controls, &right_positions, &validity)?
        });
    }
    let schema = left
        .schema()
        .iter()
        .chain(right.schema())
        .cloned()
        .collect::<Vec<_>>();
    TypedBatch::from_views(controls, &schema, &columns, left_lanes.len(), None)
}

fn allocation_error(error: &std::collections::TryReserveError) -> QueryError {
    crate::app::CassieError::ResourceLimit(format!("unable to retain typed hash join: {error}"))
        .into()
}

#[cfg(test)]
#[path = "join/tests.rs"]
mod tests;
