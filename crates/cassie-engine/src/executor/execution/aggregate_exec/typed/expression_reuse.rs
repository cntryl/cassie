//! Per-batch results captured from existing aggregate expression kernels.
use std::collections::HashMap;
use std::mem::size_of;

use crate::executor::typed_batch::capability::{self, Capability};
use crate::executor::typed_batch::{check_lane_controls, Cell, ChunkVisit, TypedBatch};
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::Expr;
use crate::types::Value;

use super::{count_overflow, query_memory_refusal, Distinct, QueryError, Spec, State};

const CACHED_CHUNK: usize = 1024;

/// Results shared by exact aggregate arguments within one input batch.
/// Slots use the source batch's position domain, including filtered views.
pub(super) struct ExpressionReuse {
    ids: HashMap<String, usize>,
    values: Vec<Vec<Option<Cell<'static>>>>,
    memory: Option<crate::runtime::QueryMemoryReservation>,
    #[cfg(test)]
    counters: ReuseCounters,
    #[cfg(test)]
    admitted_bytes: usize,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ReuseCounters {
    pub(super) evaluated_lanes: usize,
    pub(super) chunked_lanes: usize,
    pub(super) native_lanes: usize,
    pub(super) memo_misses: usize,
    pub(super) memo_hits: usize,
}

impl ExpressionReuse {
    pub(super) fn new(
        batch: &TypedBatch,
        specs: &[Spec],
        params: &[Value],
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        if controls.pauses_aggregate_input() {
            return Ok(None);
        }
        let Some(source_len) = Self::source_len(batch)? else {
            return Ok(None);
        };
        let Some((node_count, plan_bytes)) = Self::plan_share(batch, specs, params) else {
            return Ok(None);
        };
        if node_count < 2 {
            return Ok(None);
        }
        let Some(admitted_bytes) = Self::admitted_bytes(node_count, source_len, plan_bytes) else {
            return Ok(None);
        };
        let Ok(mut memory) = controls.reserve_query_memory(admitted_bytes) else {
            return Ok(None);
        };
        let mut ids = HashMap::<String, usize>::new();
        if ids.try_reserve(node_count).is_err() {
            return Ok(None);
        }
        if !Self::collect_shared_ids(batch, specs, params, &mut ids) {
            return Ok(None);
        }
        ids.retain(|_, count| *count > 1);
        let shared_nodes = ids.len();
        if shared_nodes == 0 {
            return Ok(None);
        }
        for (shared, id) in ids.values_mut().enumerate() {
            *id = shared;
        }
        let Some(retained_bytes) = Self::retained_bytes(shared_nodes, source_len, plan_bytes)
        else {
            return Ok(None);
        };
        let Some(values) = Self::allocate_values(shared_nodes, source_len) else {
            return Ok(None);
        };
        memory.shrink_to(retained_bytes);
        Ok(Some(Self {
            ids,
            values,
            memory: Some(memory),
            #[cfg(test)]
            counters: ReuseCounters::default(),
            #[cfg(test)]
            admitted_bytes,
        }))
    }

    fn source_len(batch: &TypedBatch) -> Result<Option<usize>, QueryError> {
        let mut source_len = 0_usize;
        for lane in 0..batch.len() {
            source_len = source_len.max(batch.position(lane)?.saturating_add(1));
        }
        if source_len == 0 {
            return Ok(None);
        }
        Ok(Some(source_len))
    }

    fn plan_share(batch: &TypedBatch, specs: &[Spec], params: &[Value]) -> Option<(usize, usize)> {
        let mut node_count = 0_usize;
        let mut plan_bytes = 0_usize;
        for spec in specs {
            if spec.distinct.is_none() {
                if let Some(expression) = &spec.expression {
                    if !Self::plan_cost(batch, expression, params, &mut node_count, &mut plan_bytes)
                    {
                        return None;
                    }
                }
            }
        }
        Some((node_count, plan_bytes))
    }

    fn admitted_bytes(node_count: usize, source_len: usize, plan_bytes: usize) -> Option<usize> {
        let worst_case_values = node_count
            .checked_mul(source_len)
            .and_then(|slots| slots.checked_mul(size_of::<Option<Cell<'static>>>()))?;
        let worst_case_headers = node_count.checked_mul(size_of::<Vec<Option<Cell<'static>>>>())?;
        plan_bytes
            .checked_add(worst_case_values)
            .and_then(|bytes| bytes.checked_add(worst_case_headers))
    }

    fn collect_shared_ids(
        batch: &TypedBatch,
        specs: &[Spec],
        params: &[Value],
        ids: &mut HashMap<String, usize>,
    ) -> bool {
        for spec in specs {
            if spec.distinct.is_none() {
                if let Some(expression) = &spec.expression {
                    if !Self::collect_key(batch, expression, params, &mut *ids) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn retained_bytes(shared_nodes: usize, source_len: usize, plan_bytes: usize) -> Option<usize> {
        let value_bytes = shared_nodes
            .checked_mul(source_len)
            .and_then(|slots| slots.checked_mul(size_of::<Option<Cell<'static>>>()))?;
        let retained_bytes = plan_bytes.checked_add(value_bytes).and_then(|bytes| {
            shared_nodes
                .checked_mul(size_of::<Vec<Option<Cell<'static>>>>())
                .and_then(|headers| bytes.checked_add(headers))
        })?;
        Some(retained_bytes)
    }

    fn allocate_values(
        shared_nodes: usize,
        source_len: usize,
    ) -> Option<Vec<Vec<Option<Cell<'static>>>>> {
        let mut values = Vec::new();
        if values.try_reserve_exact(shared_nodes).is_err() {
            return None;
        }
        for _ in 0..shared_nodes {
            let mut lanes = Vec::new();
            if lanes.try_reserve_exact(source_len).is_err() {
                return None;
            }
            lanes.resize(source_len, None);
            values.push(lanes);
        }
        Some(values)
    }

    fn eligible(batch: &TypedBatch, expression: &Expr, params: &[Value]) -> bool {
        TypedBatch::has_reusable_expression_shape(expression)
            && capability::expression(expression, batch.schema(), params) == Capability::NativeTyped
    }

    fn plan_cost(
        batch: &TypedBatch,
        expression: &Expr,
        params: &[Value],
        node_count: &mut usize,
        plan_bytes: &mut usize,
    ) -> bool {
        if !Self::eligible(batch, expression, params) {
            return true;
        }
        let Some(key_bytes) = TypedBatch::reusable_expression_key_len(expression) else {
            return false;
        };
        let Some(entry_bytes) = key_bytes
            .checked_add(size_of::<(String, usize)>())
            .and_then(|bytes| bytes.checked_add(96))
        else {
            return false;
        };
        let Some(next_nodes) = node_count.checked_add(1) else {
            return false;
        };
        let Some(next_bytes) = plan_bytes.checked_add(entry_bytes) else {
            return false;
        };
        *node_count = next_nodes;
        *plan_bytes = next_bytes;
        true
    }

    fn collect_key(
        batch: &TypedBatch,
        expression: &Expr,
        params: &[Value],
        ids: &mut HashMap<String, usize>,
    ) -> bool {
        if !Self::eligible(batch, expression, params) {
            return true;
        }
        let Some(key) = TypedBatch::reusable_expression_key(expression) else {
            return false;
        };
        let count = ids.entry(key).or_default();
        *count = count.saturating_add(1);
        true
    }

    /// Returns the cache ID for an exact repeated aggregate argument. Key
    /// allocation is fallible so optional reuse can be declined before work.
    pub(super) fn id_for(
        &self,
        batch: &TypedBatch,
        expression: &Expr,
        params: &[Value],
    ) -> Result<Option<usize>, ()> {
        if !Self::eligible(batch, expression, params) {
            return Ok(None);
        }
        let key = TypedBatch::reusable_expression_key(expression).ok_or(())?;
        Ok(self.ids.get(&key).copied())
    }

    pub(super) fn covers(
        &self,
        id: usize,
        batch: &TypedBatch,
        controls: &QueryExecutionControls,
    ) -> Result<bool, QueryError> {
        if batch.len() == 0 {
            return Ok(false);
        }
        for lane in 0..batch.len() {
            check_lane_controls(controls, lane)?;
            let position = batch.position(lane)?;
            if self.value(id, position).is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn value(&self, id: usize, source_position: usize) -> Option<Cell<'static>> {
        self.values.get(id)?.get(source_position).copied().flatten()
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.memory.is_some()
    }

    /// Stores only fixed-size, borrow-free primitive results. `false` means a
    /// source position fell outside the pre-admitted batch domain.
    pub(super) fn record(&mut self, id: usize, source_position: usize, cell: Cell<'_>) -> bool {
        let Some(cell) = Self::cacheable(cell) else {
            return true;
        };
        let filled = {
            let Some(slot) = self
                .values
                .get_mut(id)
                .and_then(|values| values.get_mut(source_position))
            else {
                return false;
            };
            if slot.is_some() {
                false
            } else {
                *slot = Some(cell);
                true
            }
        };
        #[cfg(test)]
        if filled {
            self.counters.memo_misses = self.counters.memo_misses.saturating_add(1);
        }
        let _ = filled;
        true
    }

    fn cacheable(cell: Cell<'_>) -> Option<Cell<'static>> {
        match cell {
            Cell::Null => Some(Cell::Null),
            Cell::Integer(value) => Some(Cell::Integer(value)),
            Cell::Float(value) => Some(Cell::Float(value)),
            Cell::Boolean(value) => Some(Cell::Boolean(value)),
            Cell::Text(_) | Cell::Scalar(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn counters(&self) -> ReuseCounters {
        self.counters
    }

    #[cfg(test)]
    pub(super) fn admitted_bytes_for_test(&self) -> usize {
        self.admitted_bytes
    }

    #[cfg(test)]
    pub(super) fn note_evaluated_lane(&mut self, path: EvaluationPath) {
        self.counters.evaluated_lanes = self.counters.evaluated_lanes.saturating_add(1);
        match path {
            EvaluationPath::Chunked => {
                self.counters.chunked_lanes = self.counters.chunked_lanes.saturating_add(1);
            }
            EvaluationPath::Native => {
                self.counters.native_lanes = self.counters.native_lanes.saturating_add(1);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn note_memo_hit(&mut self) {
        self.counters.memo_hits = self.counters.memo_hits.saturating_add(1);
    }

    pub(super) fn disable(&mut self) {
        self.ids = HashMap::new();
        self.values = Vec::new();
        drop(self.memory.take());
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum EvaluationPath {
    Chunked,
    Native,
}

pub(super) struct ReuseContext<'a> {
    pub(super) reuse_id: Option<usize>,
    pub(super) reuse: Option<&'a mut ExpressionReuse>,
}

impl<'a> ReuseContext<'a> {
    pub(super) fn new(reuse_id: Option<usize>, reuse: Option<&'a mut ExpressionReuse>) -> Self {
        Self { reuse_id, reuse }
    }

    pub(super) fn disable(&mut self) {
        if let Some(reuse) = self.reuse.as_mut() {
            reuse.disable();
        }
        self.reuse_id = None;
        self.reuse = None;
    }
}

pub(super) fn visit_native_expression(
    state: &mut State,
    distinct: &mut Option<Distinct>,
    input: &TypedBatch,
    expression: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
    context: &mut ReuseContext<'_>,
) -> (Result<bool, QueryError>, bool) {
    let mut callbacks_started = false;
    let result = input.visit_native(controls, expression, params, |lane, cell| {
        callbacks_started = true;
        check_lane_controls(controls, lane)?;
        if let (Some(id), Some(reuse)) = (context.reuse_id, context.reuse.as_deref_mut()) {
            #[cfg(test)]
            reuse.note_evaluated_lane(EvaluationPath::Native);
            if !reuse.record(id, input.position(lane)?, cell) {
                reuse.disable();
            }
        }
        if let Some(distinct) = distinct.as_mut() {
            if !distinct.insert(cell, controls)? {
                return Ok(());
            }
        }
        state.update(cell)?;
        controls.aggregate_input_retained()?;
        check_lane_controls(controls, lane.saturating_add(1))
    });
    (result, callbacks_started)
}

pub(super) fn consume_expression_chunks(
    state: &mut State,
    batch: &TypedBatch,
    expression: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
    mut context: ReuseContext<'_>,
) -> Result<bool, QueryError> {
    if matches!(state, State::Boolean(_) | State::MinMax { .. }) {
        return Ok(false);
    }
    let mut visited = false;
    let first = consume_expression_chunks_once(
        state,
        batch,
        expression,
        params,
        controls,
        &mut context,
        &mut visited,
    );
    match first {
        Err(error)
            if context
                .reuse
                .as_deref()
                .is_some_and(ExpressionReuse::is_enabled)
                && !visited
                && query_memory_refusal(&error) =>
        {
            context.disable();
            let mut retry_visited = false;
            consume_expression_chunks_once(
                state,
                batch,
                expression,
                params,
                controls,
                &mut context,
                &mut retry_visited,
            )
        }
        result => result,
    }
}

/// Folds already-cached integer results in the same bounded chunks used by
/// the ordinary integer aggregate kernel.
pub(super) fn consume_cached(
    reuse: &ExpressionReuse,
    id: usize,
    batch: &TypedBatch,
    state: &mut State,
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    if matches!(state, State::Boolean(_) | State::MinMax { .. }) {
        return Ok(false);
    }

    for lane in 0..batch.len() {
        check_lane_controls(controls, lane)?;
        let position = batch.position(lane)?;
        match reuse.value(id, position) {
            Some(Cell::Integer(_) | Cell::Null) => {}
            Some(_) | None => return Ok(false),
        }
    }

    let mut start = 0;
    while start < batch.len() {
        check_lane_controls(controls, start)?;
        let end = batch.len().min(start.saturating_add(CACHED_CHUNK));
        match &mut *state {
            State::Count(count) => {
                let mut valid = 0_usize;
                for lane in start..end {
                    let position = batch.position(lane)?;
                    if matches!(reuse.value(id, position), Some(Cell::Integer(_))) {
                        valid = valid.saturating_add(1);
                    }
                }
                let valid = i64::try_from(valid).map_err(|_| count_overflow())?;
                *count = count.checked_add(valid).ok_or_else(count_overflow)?;
            }
            State::Sum { sum, seen } => {
                for lane in start..end {
                    let position = batch.position(lane)?;
                    if let Some(Cell::Integer(value)) = reuse.value(id, position) {
                        sum.add_int(value);
                        *seen = true;
                    }
                }
            }
            State::Avg { sum, count } => {
                let mut valid = 0_usize;
                for lane in start..end {
                    let position = batch.position(lane)?;
                    if let Some(Cell::Integer(value)) = reuse.value(id, position) {
                        sum.add_int(value);
                        valid = valid.saturating_add(1);
                    }
                }
                *count = count.checked_add(valid).ok_or_else(count_overflow)?;
            }
            State::Boolean(_) | State::MinMax { .. } => unreachable!("handled above"),
        }
        check_lane_controls(controls, end)?;
        start = end;
    }
    Ok(true)
}

fn consume_expression_chunks_once(
    state: &mut State,
    batch: &TypedBatch,
    expression: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
    context: &mut ReuseContext<'_>,
    visited: &mut bool,
) -> Result<bool, QueryError> {
    batch.visit_integer_chunks(controls, expression, params, |visit| {
        *visited = true;
        match visit {
            ChunkVisit::Chunk {
                start,
                values,
                valid,
            } => {
                if let (Some(id), Some(reuse)) = (context.reuse_id, context.reuse.as_deref_mut()) {
                    for (offset, (value, valid)) in values.iter().zip(valid).enumerate() {
                        let lane = start.saturating_add(offset);
                        #[cfg(test)]
                        reuse.note_evaluated_lane(EvaluationPath::Chunked);
                        let cell = if *valid {
                            Cell::Integer(*value)
                        } else {
                            Cell::Null
                        };
                        if !reuse.record(id, batch.position(lane)?, cell) {
                            reuse.disable();
                        }
                    }
                }
                match &mut *state {
                    State::Count(count) => {
                        let valid = i64::try_from(valid.iter().filter(|valid| **valid).count())
                            .map_err(|_| count_overflow())?;
                        *count = count.checked_add(valid).ok_or_else(count_overflow)?;
                        Ok(())
                    }
                    State::Sum { sum, seen } => {
                        for (value, valid) in values.iter().zip(valid) {
                            if *valid {
                                sum.add_int(*value);
                                *seen = true;
                            }
                        }
                        Ok(())
                    }
                    State::Avg { sum, count } => {
                        let mut valid_count = 0_usize;
                        for (value, valid) in values.iter().zip(valid) {
                            if *valid {
                                sum.add_int(*value);
                                valid_count += 1;
                            }
                        }
                        *count = count.checked_add(valid_count).ok_or_else(count_overflow)?;
                        Ok(())
                    }
                    State::Boolean(_) | State::MinMax { .. } => Err(QueryError::General(
                        "chunked aggregate state is not an integer fold".to_owned(),
                    )),
                }
            }
            ChunkVisit::Lane(lane, cell) => {
                check_lane_controls(controls, lane)?;
                if let (Some(id), Some(reuse)) = (context.reuse_id, context.reuse.as_deref_mut()) {
                    #[cfg(test)]
                    reuse.note_evaluated_lane(EvaluationPath::Chunked);
                    if !reuse.record(id, batch.position(lane)?, cell) {
                        reuse.disable();
                    }
                }
                state.update(cell)?;
                check_lane_controls(controls, lane.saturating_add(1))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use crate::types::{DataType, Value};
    use std::time::Instant;

    fn specs() -> Vec<Spec> {
        let expression = super::super::subexpression_tests::direct_expression("n + 1");
        (0..2)
            .map(|_| Spec {
                column: None,
                name: "sum".to_owned(),
                state: super::super::State::new("sum").expect("SUM state"),
                merge_safe: false,
                distinct: None,
                filter: None,
                expression: Some(expression.clone()),
            })
            .collect()
    }

    fn batch() -> TypedBatch {
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        TypedBatch::from_columns(
            &controls,
            &[("n".to_owned(), DataType::BigInt)],
            &[vec![Value::Int64(2)]],
            1,
            None,
        )
        .expect("typed input")
    }

    #[test]
    fn should_decline_reuse_when_optional_scratch_exceeds_the_query_budget() {
        // Arrange
        let batch = batch();
        let limits = CassieRuntimeLimits {
            query_memory_budget_bytes: 1,
            ..CassieRuntimeLimits::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let specs = specs();

        // Act
        let reuse = ExpressionReuse::new(&batch, &specs, &[], &controls).expect("batch position");

        // Assert
        assert!(reuse.is_none());
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_allocate_empty_slots_for_the_shared_expression_nodes() {
        // Arrange
        let batch = batch();
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let specs = specs();

        // Act
        let reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
            .expect("batch position")
            .expect("admitted repeated expression");

        // Assert
        assert_eq!(reuse.ids.len(), 1);
        assert_eq!(reuse.values.len(), 1);
        assert!(reuse.values[0].iter().all(Option::is_none));
        drop(reuse);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_release_admitted_reuse_scratch_when_disabled() {
        // Arrange
        let batch = batch();
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let specs = specs();
        let mut reuse = ExpressionReuse::new(&batch, &specs, &[], &controls)
            .expect("batch position")
            .expect("admitted repeated expression");
        assert!(controls.current_query_memory_bytes() > 0);

        // Act
        reuse.disable();

        // Assert
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
