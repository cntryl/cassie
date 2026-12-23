use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};

use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::batch::RowAccess;
use crate::executor::batch::{row_tie_key, Batch, DEFAULT_BATCH_SIZE};
use crate::executor::filter;
use crate::executor::filter::SearchContext;
use crate::executor::semantic::SemanticValue;
use crate::sql::ast::{Expr, NullsOrder, OrderExpr, SelectItem, SortDirection};
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;

#[cfg(test)]
mod bit_key_tests;
#[cfg(test)]
mod numeric_key_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tie_wiring_tests;
#[cfg(test)]
mod vector_array_tests;

mod retention;
use retention::{SortRetentionContext, SortRetentionPhase};
pub(crate) mod accounting;
mod exists;
pub(crate) mod key_part;
mod streaming_top_k;
pub(crate) mod tie;
pub(crate) use streaming_top_k::StreamingTopK;
mod typed;
pub(crate) mod workspace;
pub(crate) use exists::{requires_resolver, sort_batches_resolving};
#[cfg(test)]
mod typed_tests;

pub(crate) fn sort_batches_with_controls(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    typed::sort_batches(batches, eval, controls)
}

pub(crate) fn sort_rows_with_controls<R>(
    rows: Vec<R>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<R>, crate::executor::QueryError>
where
    R: RowAccess,
{
    sort_rows_with_context(rows, eval, controls, &SortRetentionContext::default())
}

fn sort_rows_with_context<R>(
    rows: Vec<R>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
) -> Result<Vec<R>, crate::executor::QueryError>
where
    R: RowAccess,
{
    let order = eval.resolved_order();
    sort_rows_by_key(rows, controls, retention, |row| {
        eval.row_key_with_context(row, &order, retention, Some(controls))
    })
}

fn sort_rows_by_key<R: RowAccess>(
    rows: Vec<R>,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
    mut key: impl FnMut(&R) -> Result<RowKey, crate::executor::QueryError>,
) -> Result<Vec<R>, crate::executor::QueryError> {
    use cassie_runtime::memory::retained::{add, mul};

    let slots = mul(rows.len(), 2 * std::mem::size_of::<(RowKey, R)>())?;
    let headers = mul(rows.len(), 2 * std::mem::size_of::<VecDeque<(RowKey, R)>>())?;
    let run_memory = workspace::reserve(controls, add(slots, headers)?)?;
    retention.before(SortRetentionPhase::RunBacking)?;
    let mut runs = Vec::with_capacity(rows.len());
    for (lane, row) in rows.into_iter().enumerate() {
        check_query_controls_at(controls, lane)?;
        let key = key(&row)?;
        runs.push(VecDeque::from([(key, row)]));
    }
    while runs.len() > 1 {
        #[cfg(test)]
        let current_header_capacity = runs.capacity();
        let mut merged = Vec::with_capacity(runs.len().div_ceil(2));
        let mut run_iter = runs.into_iter();
        while let Some(left) = run_iter.next() {
            let Some(right) = run_iter.next() else {
                merged.push(left);
                break;
            };
            #[cfg(test)]
            let backing = if retention.has_run_probe() {
                Some(retention::RunBackingSnapshot {
                    other_deque_slots: merged
                        .iter()
                        .chain(run_iter.as_slice())
                        .try_fold(0, |slots, run| add(slots, run.capacity()))?,
                    header_slots: add(current_header_capacity, merged.capacity())?,
                    reservation_bytes: run_memory.bytes(),
                })
            } else {
                None
            };
            merged.push(merge_sorted_runs(
                left,
                right,
                controls,
                #[cfg(test)]
                retention,
                #[cfg(test)]
                backing.as_ref(),
            )?);
        }
        runs = merged;
    }
    check_query_controls(controls)?;
    let sorted = runs
        .pop()
        .unwrap_or_default()
        .into_iter()
        .map(|(_, row)| row)
        .collect();
    drop(run_memory);
    Ok(sorted)
}

fn merge_sorted_runs<R>(
    mut left: VecDeque<(RowKey, R)>,
    mut right: VecDeque<(RowKey, R)>,
    controls: &QueryExecutionControls,
    #[cfg(test)] retention: &SortRetentionContext<'_>,
    #[cfg(test)] backing: Option<&retention::RunBackingSnapshot>,
) -> Result<VecDeque<(RowKey, R)>, crate::executor::QueryError> {
    let mut merged = VecDeque::with_capacity(left.len() + right.len());
    #[cfg(test)]
    if let Some(backing) = backing {
        retention.observe_run_merge(backing, &left, &right, &merged)?;
    }
    let mut lane = 0_usize;
    while !left.is_empty() && !right.is_empty() {
        check_query_controls_at(controls, lane)?;
        lane += 1;
        if compare_row_keys(&left[0].0, &right[0].0) == Ordering::Greater {
            merged.push_back(right.pop_front().expect("right run is nonempty"));
        } else {
            merged.push_back(left.pop_front().expect("left run is nonempty"));
        }
    }
    merged.append(&mut left);
    merged.append(&mut right);
    Ok(merged)
}

/// [`check_query_controls`] for lane `lane` of a sort loop: cancellation on
/// every lane, the deadline when it is due.
fn check_query_controls_at(
    controls: &QueryExecutionControls,
    lane: usize,
) -> Result<(), crate::executor::QueryError> {
    if controls.deadline_due(lane) {
        check_query_controls(controls)
    } else {
        check_query_cancellation(controls)
    }
}

fn check_query_cancellation(
    controls: &QueryExecutionControls,
) -> Result<(), crate::executor::QueryError> {
    if controls.is_canceled() {
        return Err(crate::executor::QueryError::General(
            "query canceled".to_string(),
        ));
    }
    Ok(())
}

fn check_query_controls(
    controls: &QueryExecutionControls,
) -> Result<(), crate::executor::QueryError> {
    if controls.is_canceled() {
        return Err(crate::executor::QueryError::General(
            "query canceled".to_string(),
        ));
    }
    if controls.is_timed_out() {
        return Err(crate::executor::QueryError::General(
            "query timeout exceeded".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn top_k_batches_with_controls(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    top_needed: usize,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    typed::top_k_batches(batches, eval, top_needed, controls)
}

pub(crate) fn sort_set_rows_with_controls(
    rows: Vec<crate::executor::batch::BatchRow>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<crate::executor::batch::BatchRow>, crate::executor::QueryError> {
    typed::sort_set_rows(rows, eval, controls)
}

fn sort_set_rows_scalar(
    rows: Vec<crate::executor::batch::BatchRow>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<crate::executor::batch::BatchRow>, crate::executor::QueryError> {
    let retention = SortRetentionContext::default();
    sort_rows_by_key(rows, controls, &retention, |row| {
        eval.row_key_with_source(
            row,
            eval.order,
            &retention,
            Some(controls),
            true,
            |row, expr| eval.value(row, expr),
        )
    })
}

fn top_k_batches_with_context(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    top_needed: usize,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    if eval.order.is_empty() || top_needed == 0 {
        return Ok(Vec::new());
    }
    let order = eval.resolved_order();
    top_k_by_key(batches, top_needed, controls, retention, |row| {
        eval.row_key_with_context(row, &order, retention, Some(controls))
    })
}

fn top_k_by_key(
    batches: Vec<Batch>,
    top_needed: usize,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
    mut key: impl FnMut(
        &crate::executor::batch::BatchRow,
    ) -> Result<RowKey, crate::executor::QueryError>,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    let mut top = BinaryHeap::new();
    let mut backing_memory = controls.reserve_query_memory(0)?;
    for (lane, row) in batches.into_iter().flatten().enumerate() {
        check_query_controls_at(controls, lane)?;
        let candidate = TopCandidate {
            key: key(&row)?,
            row,
        };
        if top.len() < top_needed && top.len() == top.capacity() {
            use cassie_runtime::memory::retained::mul;

            let next_capacity = top
                .capacity()
                .checked_mul(2)
                .ok_or_else(|| {
                    cassie_runtime::CassieError::ResourceLimit(
                        "sort heap capacity overflow".to_owned(),
                    )
                })?
                .max(1)
                .min(top_needed);
            backing_memory.try_grow(mul(
                next_capacity - top.capacity(),
                std::mem::size_of::<TopCandidate>(),
            )?)?;
            retention.before(SortRetentionPhase::HeapBacking)?;
            top.try_reserve_exact(next_capacity - top.len())
                .map_err(|error| sort_allocation_error(&error))?;
        }
        push_top_candidate(&mut top, top_needed, candidate);
    }
    let _sort_scratch = controls.reserve_query_memory(cassie_runtime::memory::retained::mul(
        top.len(),
        std::mem::size_of::<TopCandidate>(),
    )?)?;
    let mut ranked = top.into_vec();
    ranked.sort_by(compare_top_candidates);
    check_query_controls(controls)?;
    chunk_rows_controlled(ranked.into_iter().map(|candidate| candidate.row), controls)
}

fn chunk_rows_controlled(
    mut rows: impl ExactSizeIterator<Item = crate::executor::batch::BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    use cassie_runtime::memory::retained::{add, mul};

    let batch_count = rows.len().div_ceil(DEFAULT_BATCH_SIZE);
    let _chunk_memory = controls.reserve_query_memory(add(
        mul(
            rows.len(),
            std::mem::size_of::<crate::executor::batch::BatchRow>(),
        )?,
        mul(batch_count, std::mem::size_of::<Batch>())?,
    )?)?;
    let mut batches = Vec::new();
    batches
        .try_reserve_exact(batch_count)
        .map_err(|error| sort_allocation_error(&error))?;
    while rows.len() > 0 {
        check_query_controls(controls)?;
        let count = rows.len().min(DEFAULT_BATCH_SIZE);
        let mut batch = Vec::new();
        batch
            .try_reserve_exact(count)
            .map_err(|error| sort_allocation_error(&error))?;
        batch.extend(rows.by_ref().take(count));
        batches.push(batch);
    }
    check_query_controls(controls)?;
    Ok(batches)
}

fn sort_allocation_error(error: &std::collections::TryReserveError) -> crate::executor::QueryError {
    cassie_runtime::CassieError::ResourceLimit(format!("unable to retain sort state: {error}"))
        .into()
}

/// Maintains the production top-k heap without query-runtime orchestration.
pub(crate) fn maintain_top_k_kernel(
    rows: Vec<crate::executor::batch::BatchRow>,
    eval: &EvalInput<'_>,
    top_needed: usize,
) -> Result<Vec<crate::executor::batch::BatchRow>, crate::executor::QueryError> {
    if eval.order.is_empty() || top_needed == 0 {
        return Ok(Vec::new());
    }
    let order = eval.resolved_order();
    let mut top = BinaryHeap::with_capacity(top_needed.saturating_add(1));
    for row in rows {
        let candidate = TopCandidate {
            key: eval.row_key(&row, &order)?,
            row,
        };
        push_top_candidate(&mut top, top_needed, candidate);
    }
    let mut ranked = top.into_vec();
    ranked.sort_by(compare_top_candidates);
    Ok(ranked.into_iter().map(|candidate| candidate.row).collect())
}

/// Resolves an ORDER BY reference to a projection alias into the aliased
/// expression.
pub(crate) fn alias_item<'a>(expr: &Expr, projection: &'a [SelectItem]) -> Option<&'a SelectItem> {
    let Expr::Column(alias) = expr else {
        return None;
    };
    if crate::sql::ColumnIdentifierPath::parse(alias).is_ok_and(|path| path.is_qualified()) {
        return None;
    }
    let reference_key = crate::sql::ColumnIdentifierPath::reference_field_key(alias);
    projection.iter().find(|item| {
        let alias = match item {
            SelectItem::Column { alias, .. }
            | SelectItem::Function { alias, .. }
            | SelectItem::Expr { alias, .. }
            | SelectItem::WindowFunction { alias, .. } => alias.as_ref(),
            SelectItem::Wildcard => None,
        };
        alias.is_some_and(|alias| {
            crate::sql::ColumnIdentifierPath::stored_field_key(alias) == reference_key
        })
    })
}

pub(crate) fn alias_expr(expr: &Expr, projection: &[SelectItem]) -> Option<Expr> {
    let item = match expr {
        Expr::IntegerLiteral(position) => {
            let item = projection.get(output_index(*position)?)?;
            if !matches!(item, SelectItem::WindowFunction { alias: Some(_), .. }) {
                return None;
            }
            item
        }
        _ => alias_item(expr, projection)?,
    };
    match item {
        SelectItem::Column { name, .. } => Some(Expr::Column(name.clone())),
        SelectItem::Function { function, .. } => Some(Expr::Function(Box::new(function.clone()))),
        SelectItem::Expr { expr, .. } => Some(expr.clone()),
        SelectItem::WindowFunction { .. } => projected_window_expr(item, projection),
        SelectItem::Wildcard => None,
    }
}

fn projected_window_expr(item: &SelectItem, projection: &[SelectItem]) -> Option<Expr> {
    let slot = projection
        .iter()
        .filter(|item| matches!(item, SelectItem::WindowFunction { .. }))
        .position(|candidate| std::ptr::eq(candidate, item))?;
    Some(Expr::Column(super::projection::window_value_key(slot)))
}

fn compare_scalar(left: &SemanticValue, right: &SemanticValue) -> Ordering {
    left.cmp(right)
}

fn compare_nulls(
    left: &SemanticValue,
    right: &SemanticValue,
    direction: &SortDirection,
    nulls: Option<NullsOrder>,
) -> Option<Ordering> {
    let left_null = left.is_null();
    let right_null = right.is_null();
    if left_null == right_null {
        return None;
    }

    let nulls = nulls.unwrap_or(match direction {
        SortDirection::Asc => NullsOrder::Last,
        SortDirection::Desc => NullsOrder::First,
    });
    Some(match (left_null, nulls) {
        (true, NullsOrder::First) | (false, NullsOrder::Last) => Ordering::Less,
        (true, NullsOrder::Last) | (false, NullsOrder::First) => Ordering::Greater,
    })
}

pub(crate) struct EvalInput<'a> {
    pub(crate) order: &'a [OrderExpr],
    pub(crate) projection: &'a [SelectItem],
    pub(crate) params: &'a [Value],
    pub(crate) search_context: Option<&'a SearchContext>,
    pub(crate) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(crate) session: Option<&'a CassieSession>,
}

impl EvalInput<'_> {
    pub(crate) fn resolved_order(&self) -> Vec<OrderExpr> {
        self.order
            .iter()
            .map(|order| OrderExpr {
                expr: alias_expr(&order.expr, self.projection)
                    .unwrap_or_else(|| order.expr.clone()),
                direction: order.direction.clone(),
                nulls: order.nulls,
            })
            .collect()
    }

    fn row_key<R: RowAccess>(
        &self,
        row: &R,
        order: &[OrderExpr],
    ) -> Result<RowKey, crate::executor::QueryError> {
        self.row_key_with_context(row, order, &SortRetentionContext::default(), None)
    }

    fn row_key_with_context<R: RowAccess>(
        &self,
        row: &R,
        order: &[OrderExpr],
        retention: &SortRetentionContext<'_>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<RowKey, crate::executor::QueryError> {
        self.row_key_with_evaluator(row, order, retention, controls, |row, expr| {
            self.value(row, expr)
        })
    }

    fn row_key_with_evaluator<R: RowAccess>(
        &self,
        row: &R,
        order: &[OrderExpr],
        retention: &SortRetentionContext<'_>,
        controls: Option<&QueryExecutionControls>,
        evaluate: impl Fn(&R, &Expr) -> Result<Value, crate::executor::QueryError>,
    ) -> Result<RowKey, crate::executor::QueryError> {
        self.row_key_with_source(row, order, retention, controls, false, evaluate)
    }

    fn row_key_with_source<R: RowAccess>(
        &self,
        row: &R,
        order: &[OrderExpr],
        retention: &SortRetentionContext<'_>,
        controls: Option<&QueryExecutionControls>,
        use_output_ordinals: bool,
        evaluate: impl Fn(&R, &Expr) -> Result<Value, crate::executor::QueryError>,
    ) -> Result<RowKey, crate::executor::QueryError> {
        use cassie_runtime::memory::retained::{add, mul};

        let mut memory = controls
            .map(|controls| {
                controls.reserve_query_memory(add(
                    std::mem::size_of::<RowKey>(),
                    mul(order.len(), std::mem::size_of::<KeyPart>())?,
                )?)
            })
            .transpose()?;
        let mut parts = Vec::with_capacity(order.len());
        for order in order {
            let semantic = if let (Some(memory), Some(controls)) = (memory.as_mut(), controls) {
                let before_key = || retention.before(SortRetentionPhase::SemanticPart);
                let (semantic, part_memory) = match &order.expr {
                    Expr::IntegerLiteral(position) if use_output_ordinals => {
                        output_sort_key(row, *position, controls, before_key)?
                    }
                    expr => {
                        let value = evaluate(row, expr)?;
                        // The row loop checks the deadline; one key checks cancellation.
                        check_query_cancellation(controls)?;
                        key_part::convert(
                            row,
                            expr,
                            value,
                            self.user_functions,
                            controls,
                            before_key,
                        )?
                    }
                };
                if !part_memory.belongs_to(controls) {
                    drop(semantic);
                    drop(part_memory);
                    return Err(cassie_runtime::CassieError::ResourceLimit(
                        "sort key owner uses a different query tracker".into(),
                    )
                    .into());
                }
                memory.absorb(part_memory);
                semantic
            } else {
                let value = evaluate(row, &order.expr)?;
                retention.before(SortRetentionPhase::SemanticPart)?;
                super::array_order::key(row, &order.expr, &value, self.user_functions, None)?
            };
            parts.push(KeyPart {
                value: semantic,
                direction: order.direction.clone(),
                nulls: order.nulls,
            });
        }
        let tie_key = if let (Some(memory), Some(controls)) = (memory.as_mut(), controls) {
            let probe = || retention.before(SortRetentionPhase::TieKey);
            let tie = tie::serialize_with_probe(row, controls, Some(&probe))?;
            let (text, tie_memory) = tie.into_parts();
            if !tie_memory.belongs_to(controls) {
                drop(text);
                drop(tie_memory);
                return Err(cassie_runtime::CassieError::ResourceLimit(
                    "sort tie owner uses a different query tracker".into(),
                )
                .into());
            }
            memory.absorb(tie_memory);
            text
        } else {
            retention.before(SortRetentionPhase::TieKey)?;
            row_tie_key(row)
        };
        if let Some(controls) = controls {
            check_query_cancellation(controls)?;
        }
        Ok(RowKey {
            parts,
            tie_key,
            _memory: memory,
        })
    }

    fn value<R: RowAccess>(
        &self,
        row: &R,
        expr: &Expr,
    ) -> Result<Value, crate::executor::QueryError> {
        filter::evaluate_expr_value(
            row,
            expr,
            self.params,
            self.search_context,
            self.user_functions,
            self.session,
            None,
        )
    }
}

/// Present the selected cell and its declared type to the existing key converter.
struct OutputSortCell<'a> {
    entry: &'a (String, Value),
    data_type: Option<&'a DataType>,
}

impl RowAccess for OutputSortCell<'_> {
    fn get(&self, name: &str) -> Option<&Value> {
        (self.entry.0 == name).then_some(&self.entry.1)
    }

    fn entries(&self) -> &[(String, Value)] {
        std::slice::from_ref(self.entry)
    }

    fn column_type(&self, name: &str) -> Option<&DataType> {
        (self.entry.0 == name).then_some(self.data_type).flatten()
    }

    fn has_array_types(&self) -> bool {
        matches!(self.data_type, Some(DataType::Array(_)))
    }

    fn entry_type(&self, index: usize) -> Option<&DataType> {
        (index == 0).then_some(self.data_type).flatten()
    }
}

fn output_index(position: i64) -> Option<usize> {
    usize::try_from(position).ok()?.checked_sub(1)
}

fn output_sort_key(
    row: &impl RowAccess,
    position: i64,
    controls: &QueryExecutionControls,
    before_key: impl FnOnce() -> Result<(), crate::executor::QueryError>,
) -> Result<
    (
        SemanticValue,
        cassie_runtime::controls::QueryMemoryReservation,
    ),
    crate::executor::QueryError,
> {
    use cassie_runtime::memory::retained::{add, value_clone_bytes};

    let (index, entry) = output_index(position)
        .and_then(|index| row.entries().get(index).map(|entry| (index, entry)))
        .ok_or_else(|| {
            crate::executor::QueryError::General(format!(
                "ORDER BY position {position} is not in select list"
            ))
        })?;
    let _scratch =
        controls.reserve_query_memory(add(entry.0.len(), value_clone_bytes(&entry.1)?)?)?;
    let cell = OutputSortCell {
        entry,
        data_type: row.entry_type(index),
    };
    key_part::convert(
        &cell,
        &Expr::Column(entry.0.clone()),
        entry.1.clone(),
        &HashMap::new(),
        controls,
        before_key,
    )
}

struct KeyPart {
    value: SemanticValue,
    direction: SortDirection,
    nulls: Option<NullsOrder>,
}

struct RowKey {
    parts: Vec<KeyPart>,
    tie_key: String,
    _memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
}

struct TopCandidate {
    key: RowKey,
    row: crate::executor::batch::BatchRow,
}

impl TopCandidate {
    fn is_better_than(&self, other: &Self) -> bool {
        compare_top_candidates(self, other) == Ordering::Less
    }
}

impl PartialEq for TopCandidate {
    fn eq(&self, other: &Self) -> bool {
        compare_top_candidates(self, other) == Ordering::Equal
    }
}

impl Eq for TopCandidate {}

impl PartialOrd for TopCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TopCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_top_candidates(self, other)
    }
}

fn compare_top_candidates(left: &TopCandidate, right: &TopCandidate) -> Ordering {
    compare_row_keys(&left.key, &right.key)
}

fn compare_row_keys(left: &RowKey, right: &RowKey) -> Ordering {
    for (left_part, right_part) in left.parts.iter().zip(&right.parts) {
        let cmp = compare_ordered_values(
            &left_part.value,
            &right_part.value,
            &left_part.direction,
            left_part.nulls,
        );
        if cmp != Ordering::Equal {
            return cmp;
        }
    }

    left.parts
        .len()
        .cmp(&right.parts.len())
        .then_with(|| left.tie_key.cmp(&right.tie_key))
}

fn compare_ordered_values(
    left: &SemanticValue,
    right: &SemanticValue,
    direction: &SortDirection,
    nulls: Option<NullsOrder>,
) -> Ordering {
    if let Some(cmp) = compare_nulls(left, right, direction, nulls) {
        return cmp;
    }

    let cmp = compare_scalar(left, right);
    if cmp == Ordering::Equal {
        return cmp;
    }
    match direction {
        SortDirection::Asc => cmp,
        SortDirection::Desc => cmp.reverse(),
    }
}

fn push_top_candidate(
    top: &mut BinaryHeap<TopCandidate>,
    top_needed: usize,
    candidate: TopCandidate,
) {
    if top.len() < top_needed {
        top.push(candidate);
    } else if top
        .peek()
        .is_some_and(|worst| candidate.is_better_than(worst))
    {
        top.pop();
        top.push(candidate);
    }
}
