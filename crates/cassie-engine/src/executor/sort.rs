use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::batch::RowAccess;
use crate::executor::batch::{row_tie_key, Batch, DEFAULT_BATCH_SIZE};
use crate::executor::filter;
use crate::executor::filter::SearchContext;
use crate::executor::semantic::SemanticValue;
use crate::sql::ast::{Expr, NullsOrder, OrderExpr, OrderPosition, SelectItem, SortDirection};
use crate::types::{ColumnName, DataType, Value};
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
pub(crate) mod runs;
use runs::sort_rows_by_key;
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
    #[cfg(test)]
    typed::polling_tests::before_poll();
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
    #[cfg(test)]
    typed::polling_tests::before_poll();
    if controls.is_canceled() {
        return Err(crate::executor::QueryError::General(
            "query canceled".to_string(),
        ));
    }
    #[cfg(test)]
    typed::polling_tests::record_clock();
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
        let key = key(&row)?;
        // Most rows of a large input rank below the worst one kept.
        if top.len() == top_needed && ranks_below_worst(&top, &key) {
            continue;
        }
        let candidate = TopCandidate {
            key: key.with_tie(&row, controls, retention)?,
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

fn ranks_below_worst(top: &BinaryHeap<TopCandidate>, key: &RowKey) -> bool {
    top.peek()
        .is_some_and(|worst| compare_key_parts(key, &worst.key).is_gt())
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
        let mut key = eval.row_key(&row, &order)?;
        key.tie_key = Some(row_tie_key(&row));
        let candidate = TopCandidate { key, row };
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
    let item = alias_item(expr, projection)?;
    match item {
        SelectItem::Column { name, .. } => Some(Expr::Column(name.clone())),
        SelectItem::Function { function, .. } => Some(Expr::Function(Box::new(function.clone()))),
        SelectItem::Expr { expr, .. } => Some(expr.clone()),
        SelectItem::WindowFunction { .. } => projected_window_expr(item, projection),
        SelectItem::Wildcard => None,
    }
}

/// The expression that the sort reads for `order` in place of the written one:
/// the window result at its place, or the item that an output name stands for.
pub(crate) fn key_expr(order: &OrderExpr, projection: &[SelectItem]) -> Option<Expr> {
    let Some(position) = order.position else {
        return alias_expr(&order.expr, projection);
    };
    let item = projection.get(position.index()?)?;
    if !matches!(item, SelectItem::WindowFunction { alias: Some(_), .. }) {
        return None;
    }
    projected_window_expr(item, projection)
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
            .map(|order| {
                let resolved = key_expr(order, self.projection);
                OrderExpr {
                    position: order.position.filter(|_| resolved.is_none()),
                    expr: resolved.unwrap_or_else(|| order.expr.clone()),
                    direction: order.direction.clone(),
                    nulls: order.nulls,
                }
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
                let (semantic, part_memory) = match order.position {
                    Some(position) if use_output_ordinals => {
                        output_sort_key(row, position, controls, before_key)?
                    }
                    _ => {
                        let expr = &order.expr;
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
        if let Some(controls) = controls {
            check_query_cancellation(controls)?;
        }
        Ok(RowKey {
            parts,
            tie_key: None,
            memory,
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
    entry: &'a (ColumnName, Value),
    data_type: Option<&'a DataType>,
}

impl RowAccess for OutputSortCell<'_> {
    fn get(&self, name: &str) -> Option<&Value> {
        (self.entry.0 == name).then_some(&self.entry.1)
    }

    fn entries(&self) -> &[(ColumnName, Value)] {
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

fn output_sort_key(
    row: &impl RowAccess,
    position: OrderPosition,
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

    let (index, entry) = position
        .index()
        .and_then(|index| row.entries().get(index).map(|entry| (index, entry)))
        .ok_or_else(|| {
            crate::executor::QueryError::General(
                "ORDER BY position is not in select list".to_string(),
            )
        })?;
    let _scratch =
        controls.reserve_query_memory(add(entry.0.len(), value_clone_bytes(&entry.1)?)?)?;
    let cell = OutputSortCell {
        entry,
        data_type: row.entry_type(index),
    };
    key_part::convert(
        &cell,
        &Expr::Column(entry.0.to_string()),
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
    /// The row's values as text, for a row that is compared on its own. A full
    /// sort builds the texts of equal rows only.
    tie_key: Option<String>,
    memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
}

impl RowKey {
    fn with_tie(
        mut self,
        row: &impl RowAccess,
        controls: &QueryExecutionControls,
        retention: &SortRetentionContext<'_>,
    ) -> Result<Self, crate::executor::QueryError> {
        let probe = || retention.before(SortRetentionPhase::TieKey);
        let (text, tie_memory) =
            tie::serialize_with_probe(row, controls, Some(&probe))?.into_parts();
        self.tie_key = Some(text);
        match &mut self.memory {
            Some(memory) => memory.absorb(tie_memory),
            None => self.memory = Some(tie_memory),
        }
        Ok(self)
    }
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
    compare_key_parts(left, right).then_with(|| left.tie_key.cmp(&right.tie_key))
}

fn compare_key_parts(left: &RowKey, right: &RowKey) -> Ordering {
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

    left.parts.len().cmp(&right.parts.len())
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
