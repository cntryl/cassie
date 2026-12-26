//! Registered aggregate windows reuse the controlled frame transition boundary.
use super::{BatchRow, QueryError, Value, WindowExecutionContext, WindowFunctionCall};
use crate::executor::filter::EvaluationMemory;
use crate::sql::ast::{Expr, FunctionCall};
use crate::sql::functions::{aggregate_window_function, FunctionId};
use crate::types::DataType;
use std::cell::RefCell;
use std::collections::HashMap;

pub(super) fn selected(function: &WindowFunctionCall) -> bool {
    aggregate_window_function(&function.name).is_some()
}

pub(super) fn data_type(
    rows: &[BatchRow],
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> DataType {
    let metadata = aggregate_window_function(&function.name).expect("registered window aggregate");
    if crate::sql::functions::regression::is_regression_function(metadata.id) {
        return if metadata.id == FunctionId::RegrCount {
            DataType::BigInt
        } else {
            DataType::Float
        };
    }
    if crate::sql::functions::statistical::is_statistical_function(metadata.id) {
        let input = rows
            .first()
            .zip(function.args.first())
            .and_then(|(row, argument)| {
                crate::executor::array_order::expression_type(row, argument, context.user_functions)
            });
        return match input {
            Some(
                DataType::Float | DataType::Extended(crate::types::extended::ExtendedType::Real),
            ) => DataType::Float,
            _ => DataType::Extended(crate::types::extended::ExtendedType::Numeric(None)),
        };
    }
    rows.first()
        .and_then(|row| {
            let aggregate = FunctionCall {
                name: function.name.clone(),
                args: function.args.clone(),
                ..FunctionCall::default()
            };
            crate::executor::array_order::expression_type(
                row,
                &Expr::Function(Box::new(aggregate)),
                context.user_functions,
            )
        })
        .unwrap_or(match metadata.id {
            FunctionId::BoolAnd | FunctionId::BoolOr => DataType::Boolean,
            _ => DataType::BigInt,
        })
}

/// The computed arguments, `FILTER` results and sort keys of an aggregate
/// window, by row and expression. A row is read by many frames and computed once.
struct Inputs {
    values: HashMap<(usize, usize), Value>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
}

/// Calls `run` with a context that computes each argument, the `FILTER` and, for
/// a written frame, each sort key of `function` at most once for each row.
pub(super) fn with_inputs_once<T>(
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
    run: impl FnOnce(&WindowExecutionContext<'_>) -> Result<T, QueryError>,
) -> Result<T, QueryError> {
    let computed = function
        .args
        .iter()
        .chain(function.filter.as_deref())
        .chain(
            function
                .order_by
                .iter()
                .filter(|_| function.frame.is_some())
                .map(|order| &order.expr),
        )
        .filter(|input| !matches!(input, Expr::Column(_) | Expr::IntegerLiteral(_)))
        .map(|input| std::ptr::from_ref(input) as usize)
        .collect::<Vec<_>>();
    if !selected(function) || computed.is_empty() {
        return run(context);
    }
    let inputs = RefCell::new(Inputs {
        values: HashMap::new(),
        memory: context.controls.reserve_query_memory(0)?,
    });
    let once =
        |row: &BatchRow, expression: &Expr, compute: &dyn Fn() -> Result<Value, QueryError>| {
            let expression_key = std::ptr::from_ref(expression) as usize;
            if !computed.contains(&expression_key) {
                return compute();
            }
            let key = (std::ptr::from_ref(row) as usize, expression_key);
            if let Some(value) = inputs.borrow().values.get(&key) {
                return Ok(value.clone());
            }
            let value = compute()?;
            let mut inputs = inputs.borrow_mut();
            // A hash table keeps free slots, so an entry counts twice.
            let entry = 2 * std::mem::size_of::<((usize, usize), Value)>();
            inputs
                .memory
                .try_grow(cassie_runtime::memory::retained::add(
                    entry,
                    cassie_runtime::memory::retained::value_clone_bytes(&value)?,
                )?)?;
            inputs.values.insert(key, value.clone());
            Ok(value)
        };
    let owned = |row: &BatchRow, expression: &Expr, memory: &EvaluationMemory| {
        once(row, expression, &|| {
            super::evaluate_owned_window_expr(row, expression, memory, context)
        })
    };
    let ordinary = |row: &BatchRow, expression: &Expr| {
        once(row, expression, &|| {
            super::evaluate_window_expr(row, expression, context)
        })
    };
    run(&WindowExecutionContext {
        evaluate: Some(&super::PhaseEvaluators {
            ordinary: &ordinary,
            owned: &owned,
        }),
        ..*context
    })
}

pub(super) fn evaluate<'a>(
    rows: impl IntoIterator<Item = &'a BatchRow>,
    function: &WindowFunctionCall,
    context: &WindowExecutionContext<'_>,
) -> Result<Value, QueryError> {
    let output = context
        .output_memory
        .expect("scalar window owns output admission");
    super::super::aggregate_exec::evaluate_window_aggregate(
        function,
        rows,
        context.params,
        context.controls,
        output,
        |row, expression, memory| {
            super::evaluate_owned_window_expr(row, expression, memory, context)
        },
    )
}

pub(super) fn metadata_bytes(rows: &[BatchRow], data_type: &DataType) -> Result<usize, QueryError> {
    use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
    let Some(row) = rows.first() else {
        return Ok(0);
    };
    if row.data_types().is_empty() && !matches!(data_type, DataType::Array(_)) {
        return Ok(0);
    }
    let slots = row
        .entries()
        .len()
        .max(row.data_types().len())
        .checked_add(1)
        .ok_or_else(|| {
            cassie_runtime::CassieError::ResourceLimit("window type metadata overflow".into())
        })?;
    let mut bytes = add(
        mul(slots, std::mem::size_of::<DataType>())?,
        std::mem::size_of::<Vec<DataType>>() + 2 * std::mem::size_of::<usize>(),
    )?;
    for kind in row.data_types().iter().chain(std::iter::once(data_type)) {
        bytes = add(bytes, data_type_clone_bytes(kind)?)?;
    }
    Ok(bytes)
}
