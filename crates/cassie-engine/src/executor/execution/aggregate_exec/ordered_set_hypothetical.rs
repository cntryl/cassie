//! Hypothetical-set rank aggregates over ordered input tuples.

use std::cmp::Ordering;
use std::mem::size_of;

use crate::executor::batch::BatchRow;
use crate::executor::semantic::compare_values;
use crate::sql::ast::{FunctionCall, NullsOrder, OrderExpr, SortDirection};
use crate::sql::functions::FunctionId;
use crate::types::Value;
use cassie_executor::aggregate::hypothetical::{count_ranks, rank_result, HypotheticalRank};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::value_clone_bytes;
use cassie_runtime::CassieError;

use super::super::{check_timeout, AggregateExecutionContext, QueryError};
use super::inputs::RetainedInputs;

type DirectInputs = RetainedInputs<Value>;
type OrderedInputs = RetainedInputs<Vec<Value>>;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum InputProgress {
    Direct,
    Ordered,
}

pub(super) fn evaluate(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
) -> Result<Value, QueryError> {
    evaluate_observed(function, rows, context, |_| {})
}

pub(super) fn evaluate_observed(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
    mut observe_retained: impl FnMut(InputProgress),
) -> Result<Value, QueryError> {
    let order_by = &function.order_by;
    if order_by.is_empty() || function.args.len() != order_by.len() {
        return Err(QueryError::General(
            "hypothetical-set aggregates require matching direct arguments and WITHIN GROUP ORDER BY keys".into(),
        ));
    }
    let mut direct = collect_direct_inputs(function, rows, context, &mut observe_retained)?;
    let inputs = collect_ordered_inputs(
        function,
        rows,
        context,
        &mut direct.retained,
        &mut observe_retained,
    )?;
    let counts = count_ranks(
        &inputs.values,
        &direct.values,
        |left, right| compare_rows(left, right, order_by),
        || check_timeout(context.controls),
    )?;
    let kind = rank_kind(function);
    Ok(rank_result(kind, inputs.values.len(), counts)?)
}

fn collect_direct_inputs(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
    observe_retained: &mut impl FnMut(InputProgress),
) -> Result<DirectInputs, QueryError> {
    let empty_row = BatchRow::new(Vec::new());
    let direct_row = rows.first().unwrap_or(&empty_row);
    let direct_capacity_bytes = function
        .args
        .len()
        .checked_mul(size_of::<Value>())
        .ok_or_else(|| {
            CassieError::ResourceLimit("hypothetical-set argument capacity overflow".into())
        })?;
    let mut direct = RetainedInputs {
        values: Vec::new(),
        capacity: context
            .controls
            .reserve_query_memory(direct_capacity_bytes)?,
        retained: context.controls.reserve_query_memory(0)?,
    };
    direct
        .values
        .try_reserve_exact(function.args.len())
        .map_err(|error| {
            CassieError::ResourceLimit(format!(
                "unable to allocate hypothetical-set arguments: {error}"
            ))
        })?;
    let actual_direct_capacity = direct.values.capacity();
    if actual_direct_capacity > function.args.len() {
        direct.capacity.try_grow(
            (actual_direct_capacity - function.args.len())
                .checked_mul(size_of::<Value>())
                .ok_or_else(|| {
                    CassieError::ResourceLimit("hypothetical-set argument capacity overflow".into())
                })?,
        )?;
    }
    for expression in &function.args {
        let temporary = super::expression_memory(
            Some(expression),
            direct_row,
            context.params,
            context.controls,
        )?;
        let value = crate::executor::filter::evaluate_expr_value(
            direct_row,
            expression,
            context.params,
            context.search_context,
            context.user_functions,
            context.session,
            None,
        )?;
        direct.retained.try_grow(value_clone_bytes(&value)?)?;
        direct.values.push(value);
        observe_retained(InputProgress::Direct);
        check_timeout(context.controls)?;
        drop(temporary);
    }
    Ok(direct)
}

fn collect_ordered_inputs(
    function: &FunctionCall,
    rows: &[BatchRow],
    context: &AggregateExecutionContext<'_>,
    retained: &mut QueryMemoryReservation,
    observe_retained: &mut impl FnMut(InputProgress),
) -> Result<OrderedInputs, QueryError> {
    let order_by = &function.order_by;
    let mut inputs = RetainedInputs {
        values: Vec::new(),
        capacity: context.controls.reserve_query_memory(0)?,
        retained: context.controls.reserve_query_memory(0)?,
    };
    for row in rows {
        check_timeout(context.controls)?;
        if !super::super::state_input::row_filter_matches(function, row, context)? {
            continue;
        }
        let key_capacity_bytes =
            order_by
                .len()
                .checked_mul(size_of::<Value>())
                .ok_or_else(|| {
                    CassieError::ResourceLimit("hypothetical-set key capacity overflow".into())
                })?;
        inputs.retained.try_grow(key_capacity_bytes)?;
        let mut key = Vec::new();
        key.try_reserve_exact(order_by.len()).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to allocate hypothetical-set key: {error}"))
        })?;
        let actual_key_capacity = key.capacity();
        if actual_key_capacity > order_by.len() {
            inputs.retained.try_grow(
                (actual_key_capacity - order_by.len())
                    .checked_mul(size_of::<Value>())
                    .ok_or_else(|| {
                        CassieError::ResourceLimit("hypothetical-set key capacity overflow".into())
                    })?,
            )?;
        }
        for order in order_by {
            check_timeout(context.controls)?;
            let temporary =
                super::expression_memory(Some(&order.expr), row, context.params, context.controls)?;
            let value = crate::executor::filter::evaluate_expr_value(
                row,
                &order.expr,
                context.params,
                context.search_context,
                context.user_functions,
                context.session,
                None,
            )?;
            retained.try_grow(value_clone_bytes(&value)?)?;
            key.push(value);
            drop(temporary);
        }
        super::grow_values(
            &mut inputs.values,
            &mut inputs.capacity,
            "hypothetical-set row",
        )?;
        inputs.values.push(key);
        observe_retained(InputProgress::Ordered);
        check_timeout(context.controls)?;
    }
    check_timeout(context.controls)?;
    super::try_sort_by(&mut inputs.values, context.controls, |left, right| {
        compare_rows(left, right, order_by)
    })?;
    check_timeout(context.controls)?;
    Ok(inputs)
}

fn rank_kind(function: &FunctionCall) -> HypotheticalRank {
    match crate::sql::functions::function(&function.name)
        .expect("hypothetical-set metadata is registered")
        .id
    {
        FunctionId::Rank => HypotheticalRank::Rank,
        FunctionId::DenseRank => HypotheticalRank::DenseRank,
        FunctionId::PercentRank => HypotheticalRank::PercentRank,
        FunctionId::CumeDist => HypotheticalRank::CumeDist,
        _ => unreachable!("only hypothetical-set aggregates reach this evaluator"),
    }
}

fn compare_rows(left: &[Value], right: &[Value], order_by: &[OrderExpr]) -> Ordering {
    for ((left, right), order) in left.iter().zip(right).zip(order_by) {
        let comparison = compare_ordered_values(left, right, order);
        if comparison != Ordering::Equal {
            return comparison;
        }
    }
    left.len().cmp(&right.len())
}

fn compare_ordered_values(left: &Value, right: &Value, order: &OrderExpr) -> Ordering {
    match (left, right) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => {
            if nulls_first(order) {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (_, Value::Null) => {
            if nulls_first(order) {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        _ => {
            let comparison = compare_values(left, right);
            match order.direction {
                SortDirection::Asc => comparison,
                SortDirection::Desc => comparison.reverse(),
            }
        }
    }
}

fn nulls_first(order: &OrderExpr) -> bool {
    match order.nulls {
        Some(NullsOrder::First) => true,
        Some(NullsOrder::Last) => false,
        None => matches!(order.direction, SortDirection::Desc),
    }
}
