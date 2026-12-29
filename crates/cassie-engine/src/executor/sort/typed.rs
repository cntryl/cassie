//! Finite direct-key ordering with admitted blocking backing and retained row owners.
use std::mem::size_of;

use super::{
    accounting, check_query_cancellation, check_query_controls, check_query_controls_at,
    chunk_rows_controlled, output_sort_key, sort_rows_by_key, sort_rows_with_controls,
    sort_set_rows_scalar, top_k_batches_with_context, top_k_by_key, Batch, EvalInput, Expr,
    KeyPart, OrderExpr, RowAccess, RowKey, SelectItem, SemanticValue, SortRetentionContext, Value,
};
use crate::executor::batch::BatchRow;
use crate::executor::typed_batch::{relational_diagnostics, row_bridge};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

#[cfg(test)]
pub(super) mod polling_tests;

pub(super) fn sort_batches(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    check_query_controls(controls)?;
    if eval.order.is_empty() {
        return Ok(batches);
    }
    if batches.iter().all(Vec::is_empty) {
        relational_diagnostics::publish("sort", "empty_relation");
        return Ok(Vec::new());
    }
    let rows = flatten(batches, controls)?;
    let (rows, path) = ordered_rows(rows, eval, controls, false)?;
    let mut output = chunk_rows_controlled(rows.into_iter(), controls)?;
    crate::executor::batch::settle(controls, &mut output, None)?;
    relational_diagnostics::publish("sort", path);
    Ok(output)
}

pub(super) fn sort_set_rows(
    rows: Vec<BatchRow>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, crate::executor::QueryError> {
    let (rows, path) = ordered_rows(rows, eval, controls, true)?;
    let mut output = vec![rows];
    crate::executor::batch::settle(controls, &mut output, None)?;
    relational_diagnostics::publish("sort", path);
    Ok(output.pop().unwrap_or_default())
}

fn ordered_rows(
    rows: Vec<BatchRow>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
    set_order: bool,
) -> Result<(Vec<BatchRow>, &'static str), crate::executor::QueryError> {
    check_query_controls(controls)?;
    if rows.is_empty() || eval.order.is_empty() {
        return Ok((rows, "empty_relation"));
    }
    let scalar_sort = |rows| {
        if set_order {
            sort_set_rows_scalar(rows, eval, controls)
        } else {
            sort_rows_with_controls(rows, eval, controls)
        }
    };
    if controls.uses_relational_cte_boundary() {
        return scalar_sort(rows).map(|rows| (rows, "scalar_cte_materialization"));
    }
    let Some(order) = DirectOrder::new(eval, controls, set_order)? else {
        return scalar_sort(rows).map(|rows| (rows, "scalar_expression_order"));
    };
    let _memory = admit_rows(&rows, &order.order, controls)?;
    let Some(columns) = direct_columns(&rows, &order.order, controls)? else {
        return scalar_sort(rows).map(|rows| (rows, "scalar_expression_order"));
    };
    let native = native_columns(&rows, &columns, controls)?;
    let rows = sort_rows_by_key(rows, controls, &SortRetentionContext::default(), |row| {
        direct_key(row, &order.order, native, eval, controls)
    })?;
    check_query_controls(controls)?;
    Ok((rows, key_path(native.is_some())))
}

/// The key columns' positions when every one of them holds native scalars.
fn native_columns<'a>(
    rows: &[BatchRow],
    columns: &'a [usize],
    controls: &QueryExecutionControls,
) -> Result<Option<&'a [usize]>, crate::executor::QueryError> {
    if controls.uses_relational_cte_boundary() {
        return Ok(None);
    }
    Ok(row_bridge::native_columns(controls, rows, columns)?.then_some(columns))
}

pub(super) fn top_k_batches(
    batches: Vec<Batch>,
    eval: &EvalInput<'_>,
    count: usize,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, crate::executor::QueryError> {
    check_query_controls(controls)?;
    if count == 0 || eval.order.is_empty() {
        relational_diagnostics::publish("top_k", "empty_relation");
        return Ok(Vec::new());
    }
    if batches.iter().all(Vec::is_empty) {
        relational_diagnostics::publish("top_k", "empty_relation");
        return Ok(Vec::new());
    }
    if controls.uses_relational_cte_boundary() {
        let output = top_k_batches_with_context(
            batches,
            eval,
            count,
            controls,
            &SortRetentionContext::default(),
        )?;
        relational_diagnostics::publish("top_k", "scalar_cte_materialization");
        return Ok(output);
    }
    let Some(order) = DirectOrder::new(eval, controls, false)? else {
        let output = top_k_batches_with_context(
            batches,
            eval,
            count,
            controls,
            &SortRetentionContext::default(),
        )?;
        relational_diagnostics::publish("top_k", "scalar_expression_order");
        return Ok(output);
    };
    let rows = flatten(batches, controls)?;
    if rows.is_empty() {
        relational_diagnostics::publish("top_k", "empty_relation");
        return Ok(Vec::new());
    }
    let _memory = admit_rows(&rows, &order.order, controls)?;
    let Some(columns) = direct_columns(&rows, &order.order, controls)? else {
        let output = top_k_batches_with_context(
            vec![rows],
            eval,
            count,
            controls,
            &SortRetentionContext::default(),
        )?;
        relational_diagnostics::publish("top_k", "scalar_expression_order");
        return Ok(output);
    };
    let native = native_columns(&rows, &columns, controls)?;
    let mut output = top_k_by_key(
        vec![rows],
        count,
        controls,
        &SortRetentionContext::default(),
        |row| direct_key(row, &order.order, native, eval, controls),
    )?;
    crate::executor::batch::settle(controls, &mut output, None)?;
    check_query_controls(controls)?;
    relational_diagnostics::publish("top_k", key_path(native.is_some()));
    Ok(output)
}

const fn key_path(native: bool) -> &'static str {
    if native {
        "native_primitive_keys"
    } else {
        "bounded_semantic_keys"
    }
}

pub(super) fn flatten(
    batches: Vec<Batch>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, crate::executor::QueryError> {
    check_query_controls(controls)?;
    let count = batches
        .iter()
        .try_fold(0, |count, batch| add(count, batch.len()))?;
    // The rows' own leases cover the directories this one replaces.
    let _memory = controls.reserve_query_memory(mul(count, size_of::<BatchRow>())?)?;
    let mut rows = Vec::with_capacity(count);
    for batch in batches {
        for (lane, row) in batch.into_iter().enumerate() {
            check_query_controls_at(controls, lane)?;
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Admits rows that arrived without an owner, and one row's name resolution.
fn admit_rows(
    rows: &[BatchRow],
    order: &[OrderExpr],
    controls: &QueryExecutionControls,
) -> Result<QueryMemoryReservation, crate::executor::QueryError> {
    let lookup_scratch = order.iter().try_fold(0, |bytes, order| match &order.expr {
        Expr::Column(name) => add(bytes, add(512, mul(name.len(), 32)?)?),
        Expr::IntegerLiteral(_) => Ok(bytes),
        _ => unreachable!("resolved direct order"),
    })?;
    let bytes = rows.iter().try_fold(lookup_scratch, |bytes, row| {
        let body = row.unleased_body_bytes()?;
        if body == 0 {
            return Ok(bytes);
        }
        add(bytes, add(body, row.pending_lookup_bytes()?)?)
    })?;
    controls
        .reserve_query_memory(bytes)
        .map_err(crate::executor::QueryError::from)
}

struct DirectOrder {
    order: Vec<OrderExpr>,
    _memory: QueryMemoryReservation,
}

impl DirectOrder {
    fn new(
        eval: &EvalInput<'_>,
        controls: &QueryExecutionControls,
        set_order: bool,
    ) -> Result<Option<Self>, crate::executor::QueryError> {
        let mut names = 0;
        for order in eval.order {
            match (&order.expr, order.position) {
                // The compound tail is parsed against the final output tuple.
                (_, Some(_)) if set_order => {}
                (Expr::Column(name), None) => names = add(names, name.len())?,
                _ => return Ok(None),
            }
        }
        let names = eval
            .projection
            .iter()
            .try_fold(names, |bytes, item| match item {
                SelectItem::Column { name, alias, .. }
                | SelectItem::Expr {
                    expr: Expr::Column(name),
                    alias,
                } => add(
                    bytes,
                    add(name.len(), alias.as_ref().map_or(0, String::len))?,
                ),
                SelectItem::Expr { alias, .. }
                | SelectItem::Function { alias, .. }
                | SelectItem::WindowFunction { alias, .. } => {
                    add(bytes, alias.as_ref().map_or(0, String::len))
                }
                SelectItem::Wildcard => Ok(bytes),
            })?;
        let memory = controls.reserve_query_memory(add(
            mul(eval.order.len(), size_of::<OrderExpr>() + 512)?,
            mul(names, 32)?,
        )?)?;
        let mut order = Vec::with_capacity(eval.order.len());
        for item in eval.order {
            check_query_controls(controls)?;
            let expr = match super::alias_item(&item.expr, eval.projection) {
                Some(
                    SelectItem::Column { name, .. }
                    | SelectItem::Expr {
                        expr: Expr::Column(name),
                        ..
                    },
                ) => Expr::Column(name.clone()),
                Some(projected @ SelectItem::WindowFunction { .. }) => {
                    let Some(expr) = super::projected_window_expr(projected, eval.projection)
                    else {
                        return Ok(None);
                    };
                    expr
                }
                Some(_) => return Ok(None),
                None => item.expr.clone(),
            };
            order.push(OrderExpr {
                expr,
                direction: item.direction.clone(),
                nulls: item.nulls,
                position: item.position,
            });
        }
        Ok(Some(Self {
            order,
            _memory: memory,
        }))
    }
}

fn direct_columns(
    rows: &[BatchRow],
    order: &[OrderExpr],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<usize>>, crate::executor::QueryError> {
    let mut columns = Vec::with_capacity(order.len());
    for order in order {
        let mut previous = None;
        for (lane, row) in rows.iter().enumerate() {
            check_query_controls_at(controls, lane)?;
            let index = match (order.position, &order.expr) {
                (Some(position), _) => position
                    .index()
                    .filter(|index| *index < row.entries().len()),
                (None, Expr::Column(name)) => row.get(name).and_then(|value| {
                    row.entries()
                        .iter()
                        .position(|(_, cell)| std::ptr::eq(cell, value))
                }),
                (None, _) => unreachable!("direct order"),
            };
            let Some(index) = index else {
                return Ok(None);
            };
            if previous.is_some_and(|previous| previous != index) {
                return Ok(None);
            }
            previous = Some(index);
        }
        columns.push(previous.expect("nonempty rows checked"));
    }
    Ok(Some(columns))
}

fn direct_key(
    row: &BatchRow,
    order: &[OrderExpr],
    native: Option<&[usize]>,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<RowKey, crate::executor::QueryError> {
    let mut memory = controls.reserve_query_memory(mul(order.len(), size_of::<KeyPart>())?)?;
    let mut parts = Vec::with_capacity(order.len());
    // Only the checked sort and top-k row loops supply native columns. Their
    // short primitive keys belong to that lane; streaming and semantic keys
    // still take the full check. A diagnostic pause forces every clock read.
    let bounded_native = native.is_some()
        && order.len() < cassie_runtime::request::DEADLINE_CHECK_LANES
        && !controls.deadline_due(1);
    for (index, order) in order.iter().enumerate() {
        if bounded_native {
            check_query_cancellation(controls)?;
        } else {
            check_query_controls(controls)?;
        }
        let semantic = if let Some(columns) = native {
            SemanticValue::from_value(&row.entries()[columns[index]].1)
        } else if let Some(position) = order.position {
            let (semantic, part_memory) = output_sort_key(row, position, controls, || Ok(()))?;
            memory.absorb(part_memory);
            semantic
        } else {
            named_key(row, &order.expr, &mut memory, eval, controls)?
        };
        parts.push(KeyPart {
            value: semantic,
            direction: order.direction.clone(),
            nulls: order.nulls,
        });
    }
    Ok(RowKey {
        parts,
        tie_key: None,
        memory: Some(memory),
    })
}

fn named_key(
    row: &BatchRow,
    expr: &Expr,
    memory: &mut QueryMemoryReservation,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<SemanticValue, crate::executor::QueryError> {
    let Expr::Column(name) = expr else {
        unreachable!("direct order")
    };
    // A missing direct field has the same NULL value as scalar column lookup.
    let value = row.get(name).unwrap_or(&Value::Null);
    let _scratch =
        controls.reserve_query_memory(accounting::type_scratch(row, expr, eval.user_functions)?)?;
    let data_type = row
        .has_array_types()
        .then(|| crate::executor::array_order::expression_type(row, expr, eval.user_functions))
        .flatten();
    memory.try_grow(accounting::conversion_bytes(value, data_type.as_ref())?)?;
    // This borrowed-value bound precedes every rich clone/semantic adaptation.
    Ok(crate::executor::array_order::key(
        row,
        expr,
        value,
        eval.user_functions,
        Some(controls),
    )?)
}

pub(super) fn streaming_direct_key(
    row: &BatchRow,
    eval: &EvalInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<RowKey, crate::executor::QueryError> {
    direct_key(row, eval.order, None, eval, controls)
}
