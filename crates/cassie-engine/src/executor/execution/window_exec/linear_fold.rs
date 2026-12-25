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
    );
    let unique_default_order =
        function.frame.is_none() && proves_unique_order_key(function, source);
    if !explicit_cumulative && !unique_default_order {
        return Ok(None);
    }
    if count_rows {
        return Ok(Some(Plan::Cumulative));
    }
    match builtin.id {
        FunctionId::Count => Ok(Some(Plan::Cumulative)),
        FunctionId::Sum if provably_integer_sum(rows, function, context) => {
            Ok(Some(Plan::Cumulative))
        }
        _ => Ok(None),
    }
}

fn provably_integer_sum(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> bool {
    let (Some(row), [argument]) = (rows.first(), function.args.as_slice()) else {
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
