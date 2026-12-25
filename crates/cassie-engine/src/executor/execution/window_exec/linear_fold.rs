//! One admitted fold for the selected full count and cumulative frames.

use crate::executor::batch::BatchRow;
use crate::executor::execution::aggregate_exec::WindowFold;
use crate::sql::ast::{Expr, WindowFrame, WindowFrameBound, WindowFrameExclusion, WindowFrameUnit};
use crate::sql::functions::{aggregate_window_function, FunctionId};
use crate::types::{DataType, Value};

use super::{
    evaluate_owned_window_expr, DirectWindowSource, QueryError, WindowExecutionContext,
    WindowFunctionCall,
};

#[derive(Clone, Copy)]
pub(super) enum Plan {
    FullCount,
    Cumulative,
}

pub(super) fn select(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    source: Option<DirectWindowSource<'_>>,
    context: &WindowExecutionContext<'_>,
) -> Result<Option<Plan>, QueryError> {
    if function.filter.is_some() || context.evaluate.is_some() {
        return Ok(None);
    }
    let Some(builtin) = aggregate_window_function(&function.name) else {
        return Ok(None);
    };
    let count_rows = builtin.id == FunctionId::Count
        && matches!(function.args.as_slice(), [Expr::IntegerLiteral(1)]);
    if count_rows
        && function.frame.is_none()
        && function.partition_by.is_empty()
        && function.order_by.is_empty()
    {
        return Ok(Some(Plan::FullCount));
    }
    let explicit_cumulative = matches!(
        function.frame.as_ref(),
        Some(WindowFrame {
            unit: WindowFrameUnit::Rows,
            start: WindowFrameBound::UnboundedPreceding,
            end: WindowFrameBound::CurrentRow,
            exclusion: WindowFrameExclusion::NoOthers,
        })
    ) && function
        .order_by
        .iter()
        .all(|order| matches!(order.expr, Expr::Column(_)));
    let unique_default_order =
        function.frame.is_none() && proves_unique_order_key(function, source);
    if !explicit_cumulative && !unique_default_order {
        return Ok(None);
    }
    if count_rows {
        return Ok(Some(Plan::Cumulative));
    }
    let Some(source) = source else {
        return Ok(None);
    };
    let eligible = match (builtin.id, function.args.as_slice()) {
        (FunctionId::Count | FunctionId::Sum, [Expr::Column(name)]) => {
            prove_direct_column(rows, name, builtin.id == FunctionId::Sum, source, context)?
        }
        // With a unique default order, each row contributes once even for an
        // integer expression such as nextval(). Replaying it changes the result.
        (FunctionId::Sum, [argument]) if unique_default_order => {
            provably_integer_sum(rows, argument, context)
        }
        _ => false,
    };
    Ok(eligible.then_some(Plan::Cumulative))
}

fn prove_direct_column(
    rows: &[BatchRow],
    name: &str,
    integer_sum: bool,
    source: DirectWindowSource<'_>,
    context: &WindowExecutionContext<'_>,
) -> Result<bool, QueryError> {
    if rows.is_empty()
        || source
            .catalog
            .collection_storage_id(source.collection)
            .is_none_or(|id| id == 0)
        || crate::sql::projection_slot::ProjectionSlot::parse(name).is_some()
    {
        return Ok(false);
    }
    let _names =
        context
            .controls
            .reserve_query_memory(crate::executor::scan::identifier_scratch_bytes(
                name.len(),
                None,
            )?)?;
    let Some((slot, stored_name, _)) = local_cell(&rows[0], name) else {
        return Ok(false);
    };
    let integer = if integer_sum {
        let kind = match rows[0].data_types().get(slot) {
            Some(data_type) => NativeInteger::select(data_type),
            None => source
                .catalog
                .inspect_collection_schema(source.collection, |schema| {
                    // Ordinary RowStore rows need no attached primitive type metadata.
                    schema
                        .field(stored_name)
                        .and_then(|field| NativeInteger::select(&field.data_type))
                })
                .flatten(),
        };
        let Some(kind) = kind else {
            return Ok(false);
        };
        Some(kind)
    } else {
        None
    };
    for row in rows {
        context.controls.check_interruption()?;
        let Some((current, field, value)) = local_cell(row, name) else {
            return Ok(false);
        };
        if current != slot || field != stored_name {
            return Ok(false);
        }
        if let Some(kind) = integer {
            if row
                .data_types()
                .get(current)
                .is_some_and(|declared| NativeInteger::select(declared) != Some(kind))
                || !kind.accepts(value)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// Use the ordinary identifier resolver, then confirm the same local slot;
// an outer alias or other result outside the current row cannot prove a type.
fn local_cell<'a>(row: &'a BatchRow, name: &str) -> Option<(usize, &'a str, &'a Value)> {
    let value = row.get(name)?;
    row.entries()
        .iter()
        .enumerate()
        .find_map(|(index, (field, cell))| {
            std::ptr::eq(cell, value).then_some((index, field.as_str(), value))
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeInteger {
    Small,
    Int,
}

impl NativeInteger {
    fn select(declared: &DataType) -> Option<Self> {
        match declared {
            DataType::SmallInt => Some(Self::Small),
            DataType::Int => Some(Self::Int),
            _ => None,
        }
    }

    fn accepts(self, value: &Value) -> bool {
        match (self, value) {
            (_, Value::Null) => true,
            (Self::Small, Value::Int64(value)) => i16::try_from(*value).is_ok(),
            (Self::Int, Value::Int64(value)) => i32::try_from(*value).is_ok(),
            _ => false,
        }
    }
}

fn provably_integer_sum(
    rows: &[BatchRow],
    argument: &Expr,
    context: &WindowExecutionContext<'_>,
) -> bool {
    let Some(row) = rows.first() else {
        return false;
    };
    crate::executor::array_order::expression_type(row, argument, context.user_functions)
        .is_some_and(|data_type| {
            matches!(
                data_type,
                DataType::SmallInt | DataType::Int | DataType::BigInt
            )
        })
}

fn proves_unique_order_key(
    function: &WindowFunctionCall,
    source: Option<DirectWindowSource<'_>>,
) -> bool {
    let [order] = function.order_by.as_slice() else {
        return false;
    };
    let Expr::Column(field) = &order.expr else {
        return false;
    };
    let Some(source) = source else {
        return false;
    };
    let mut constraints = source
        .catalog
        .get_constraints(source.collection)
        .into_iter()
        .filter(|constraint| constraint.primary_key);
    constraints
        .next()
        .is_some_and(|constraint| constraint.field == *field && constraints.next().is_none())
}

pub(super) fn evaluate(
    plan: Plan,
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    indices: &[usize],
    values: &mut [Value],
    context: &WindowExecutionContext<'_>,
) -> Result<(), QueryError> {
    let output = context.output_memory.expect("scalar output owner");
    let mut fold = WindowFold::new_linear(function, context.params, context.controls)?;
    let evaluate =
        |row: &BatchRow, expression: &Expr, memory: &crate::executor::filter::EvaluationMemory| {
            evaluate_owned_window_expr(row, expression, memory, context)
        };
    match plan {
        Plan::FullCount => {
            for &index in indices {
                fold.push(&rows[index], evaluate)?;
            }
            let Value::Int64(count) = fold.finish(output)? else {
                return Err(QueryError::General(
                    "linear count lost its BIGINT result".into(),
                ));
            };
            for &index in indices {
                context.controls.check_interruption()?;
                values[index] = Value::Int64(count);
            }
        }
        Plan::Cumulative => {
            for &index in indices {
                fold.push(&rows[index], evaluate)?;
                values[index] = fold.snapshot_fixed(output)?;
            }
        }
    }
    Ok(())
}
