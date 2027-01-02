//! Engine-owned resource admission and diagnostics for scalar math.
use super::{QueryError, Value};
use crate::types::extended::numeric::{math, Numeric};
use crate::types::extended::TypeInputError;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "math_power_resource_tests.rs"]
mod power_resource_tests;

fn input_error(error: TypeInputError) -> QueryError {
    if error.sqlstate == "22012" {
        return QueryError::General("division by zero".to_string());
    }
    QueryError::Cassie(CassieError::TypeInput(error))
}

fn map_error<E>(
    error: cassie_expressions::math::Error<E>,
    caller_error: impl FnOnce(E) -> QueryError,
) -> QueryError {
    use cassie_expressions::math::Error as MathError;

    match error {
        MathError::General(message) => QueryError::General(message),
        MathError::Execution(message) => CassieError::Execution(message).into(),
        MathError::Unsupported(message) => CassieError::Unsupported(message).into(),
        MathError::FloatInput(error) => CassieError::FloatInput(error).into(),
        MathError::TypeInput(error) => input_error(error),
        MathError::FloatPowerOverflow => QueryError::FloatPowerOverflow,
        MathError::FloatPowerUnderflow => QueryError::FloatPowerUnderflow,
        MathError::Caller(error) => caller_error(error),
    }
}

/// Evaluates SQL math builtins, keeping query admission and diagnostics local.
pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
    memory: Option<&super::super::EvaluationMemory>,
) -> Option<Result<Value, QueryError>> {
    cassie_expressions::math::evaluate(
        name,
        args,
        |base, exponent| numeric_power(base, exponent, controls, memory),
        || {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            Ok(())
        },
    )
    .map(|result| result.map_err(|error| map_error(error, std::convert::identity)))
}

fn numeric_power(
    base: &Numeric,
    exponent: &Numeric,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
    memory: Option<&super::super::EvaluationMemory>,
) -> Result<Numeric, QueryError> {
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    let preflight_bytes =
        math::power_preflight_workspace_bytes(base, exponent).ok_or_else(|| {
            CassieError::ResourceLimit("numeric power preflight workspace size overflow".into())
        })?;
    let mut owner = memory
        .map(|memory| memory.scope(preflight_bytes))
        .transpose()?;
    let mut temporary = if owner.is_none() {
        controls
            .map(|controls| controls.reserve_query_memory(preflight_bytes))
            .transpose()?
    } else {
        None
    };
    let bytes = math::power_workspace_bytes(base, exponent).ok_or_else(|| {
        CassieError::ResourceLimit("numeric power workspace size overflow".into())
    })?;
    if let Some(owner) = owner.as_mut() {
        owner.ensure_admitted(bytes)?;
    } else if let Some(temporary) = temporary.as_mut() {
        if bytes > preflight_bytes {
            temporary.try_grow(bytes - preflight_bytes)?;
        }
    }
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    let mut check = || {
        controls.map_or(
            Ok(()),
            cassie_runtime::controls::QueryExecutionControls::check_interruption,
        )
    };
    let result =
        math::power_with_check(base, exponent, &mut check).map_err(|error| match error {
            math::PowerError::TypeInput(error) => input_error(error),
            math::PowerError::Interruption(error) => error.into(),
        })?;
    if let Some(owner) = owner.as_mut() {
        owner.retain(result.heap_bytes());
    }
    Ok(result)
}

pub(in crate::executor::filter) fn power(left: f64, right: f64) -> Result<f64, QueryError> {
    cassie_expressions::math::float_power(left, right)
        .map_err(|error| map_error(error, |never| match never {}))
}

pub(in crate::executor::filter) fn numeric_as_f64(value: &Numeric) -> Result<f64, QueryError> {
    cassie_expressions::math::numeric_as_f64(value)
        .map_err(|error| map_error(error, |never| match never {}))
}
