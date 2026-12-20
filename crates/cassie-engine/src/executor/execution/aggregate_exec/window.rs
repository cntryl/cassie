//! Controlled frame folds share the existing grouped accumulator math.
use std::mem::size_of;

use crate::executor::batch::BatchRow;
use crate::executor::filter::EvaluationMemory;
use crate::sql::ast::{Expr, FunctionCall, WindowFunctionCall};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, value_clone_bytes};

use super::state::AggregateAccumulator;
use super::QueryError;
use cassie_executor::aggregate::numeric::NumericSum;

pub(super) fn evaluate<'a>(
    function: &WindowFunctionCall,
    rows: impl IntoIterator<Item = &'a BatchRow>,
    params: &[Value],
    controls: &QueryExecutionControls,
    output: &EvaluationMemory,
    evaluate: impl Fn(&BatchRow, &Expr, &EvaluationMemory) -> Result<Value, QueryError>,
) -> Result<Value, QueryError> {
    let mut fold = WindowFold::new(function, params, controls)?;
    for row in rows {
        fold.push(row, &evaluate)?;
    }
    fold.finish(output)
}

pub(in crate::executor::execution) struct WindowFold<'a> {
    function: &'a WindowFunctionCall,
    params: &'a [Value],
    controls: &'a QueryExecutionControls,
    aggregate: FunctionCall,
    accumulator: AggregateAccumulator,
    retained: QueryMemoryReservation,
    _call_memory: QueryMemoryReservation,
    #[cfg(test)]
    linear: bool,
}

impl<'a> WindowFold<'a> {
    fn new(
        function: &'a WindowFunctionCall,
        params: &'a [Value],
        controls: &'a QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        controls.check_interruption()?;
        let call_memory =
            controls.reserve_query_memory(add(size_of::<FunctionCall>(), function.name.len())?)?;
        let name = match crate::sql::functions::aggregate_window_function(&function.name)
            .map(|metadata| metadata.id)
        {
            Some(crate::sql::functions::FunctionId::Count) => "count",
            Some(crate::sql::functions::FunctionId::Sum) => "sum",
            _ => function.name.as_str(),
        };
        let aggregate = FunctionCall {
            name: name.to_owned(),
            ..FunctionCall::default()
        };
        let accumulator = AggregateAccumulator::new_with_arguments(&aggregate, &function.args);
        let retained = controls.reserve_query_memory(accumulator.retained_bytes())?;
        Ok(Self {
            function,
            params,
            controls,
            aggregate,
            accumulator,
            retained,
            _call_memory: call_memory,
            #[cfg(test)]
            linear: false,
        })
    }

    pub(in crate::executor::execution) fn new_linear(
        function: &'a WindowFunctionCall,
        params: &'a [Value],
        controls: &'a QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let fold = Self::new(function, params, controls)?;
        #[cfg(test)]
        let fold = Self {
            linear: true,
            ..fold
        };
        Ok(fold)
    }

    pub(in crate::executor::execution) fn push(
        &mut self,
        row: &BatchRow,
        evaluate: impl Fn(&BatchRow, &Expr, &EvaluationMemory) -> Result<Value, QueryError>,
    ) -> Result<(), QueryError> {
        let Self {
            function,
            params,
            controls,
            aggregate,
            accumulator,
            retained,
            ..
        } = self;
        controls.check_interruption()?;
        let inputs = EvaluationMemory::new(controls)?;
        let value = |expression: &Expr| {
            let _scratch = controls.reserve_query_memory(
                super::super::source::source_set_function::argument_scratch(
                    expression, params, row,
                )?,
            )?;
            let value = evaluate(row, expression, &inputs)?;
            inputs.grow(value_clone_bytes(&value)?)?;
            Ok::<_, QueryError>(value)
        };
        if let Some(predicate) = &function.filter {
            match value(predicate)? {
                Value::Bool(true) => {}
                Value::Bool(false) | Value::Null => return Ok(()),
                _ => {
                    return Err(QueryError::General(
                        "FILTER requires BOOLEAN or SQL NULL".into(),
                    ))
                }
            }
        }
        let first = match function.args.first() {
            Some(expression) => value(expression)?,
            None => Value::Null,
        };
        let second = function.args.get(1).map(value).transpose()?;
        let _working = controls.reserve_query_memory(working_bytes(accumulator, Some(&first))?)?;
        #[cfg(test)]
        tests::before_transition(controls);
        accumulator.update_values(aggregate, first, None, second)?;
        let bytes = accumulator.retained_bytes();
        if bytes > retained.bytes() {
            retained.try_grow(bytes - retained.bytes())?;
        } else {
            retained.shrink_to(bytes);
        }
        controls.aggregate_input_retained()?;
        #[cfg(test)]
        tests::after_transition(self.linear);
        controls.check_interruption()?;
        Ok(())
    }

    pub(in crate::executor::execution) fn finish(
        self,
        output: &EvaluationMemory,
    ) -> Result<Value, QueryError> {
        finish(self.accumulator, self.controls, output)
    }

    pub(in crate::executor::execution) fn snapshot_fixed(
        &self,
        output: &EvaluationMemory,
    ) -> Result<Value, QueryError> {
        // Prefix output cannot consume the accumulator. Copy only admitted
        // inline states, with a second inline reservation through finalization.
        let _snapshot = self
            .controls
            .reserve_query_memory(size_of::<AggregateAccumulator>())?;
        let snapshot = match &self.accumulator {
            AggregateAccumulator::Count { count } => AggregateAccumulator::Count { count: *count },
            AggregateAccumulator::Sum {
                sum: NumericSum::Int(sum),
                seen,
            } => AggregateAccumulator::Sum {
                sum: NumericSum::Int(*sum),
                seen: *seen,
            },
            _ => {
                return Err(QueryError::General(
                    "linear window lost its fixed accumulator".into(),
                ))
            }
        };
        finish(snapshot, self.controls, output)
    }
}

fn finish(
    accumulator: AggregateAccumulator,
    controls: &QueryExecutionControls,
    output: &EvaluationMemory,
) -> Result<Value, QueryError> {
    controls.check_interruption()?;
    let _working = controls.reserve_query_memory(working_bytes(&accumulator, None)?)?;
    let result = accumulator.finish()?;
    // Result allocation remains covered by finalization workspace until its
    // physical ownership is transferred into the shared window-row lease.
    output.grow(value_clone_bytes(&result)?)?;
    controls.check_interruption()?;
    Ok(result)
}

fn working_bytes(
    accumulator: &AggregateAccumulator,
    input: Option<&Value>,
) -> Result<usize, QueryError> {
    match accumulator {
        AggregateAccumulator::Statistical(state) => {
            state.working_bytes(input).map_err(QueryError::from)
        }
        _ => Ok(0),
    }
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
#[cfg(test)]
pub(in crate::executor::execution) use tests::{observe_window_work, WindowWork};
