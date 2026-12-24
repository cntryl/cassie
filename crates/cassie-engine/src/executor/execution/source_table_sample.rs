//! Row selection for the selected PostgreSQL TABLESAMPLE methods.

use super::super::subquery_runs::Subqueries;
use super::{
    check_timeout, execute_query_source, BatchRow, CteContext, Expr, QueryError, QuerySource,
    SourceExecution, SourceExecutionEnv, Value,
};
use crate::sql::ast::TableSampleMethod;
use crate::types::typed::TypedValue;
use cassie_executor::table_sample_policy::{SampleMethod, SamplePercentage, TableSamplePolicy};
use std::num::NonZeroU32;

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    method: TableSampleMethod,
    (rate, repeatable): (&Expr, Option<&Expr>),
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
    qualify: bool,
) -> SourceExecution {
    check_timeout(env.controls)?;
    // The arguments can name the row around the query and hold subqueries.
    let empty = BatchRow::from_projected_values(Vec::new());
    let row = outer_row.unwrap_or(&empty);
    let arguments = std::iter::once(rate).chain(repeatable);
    let subqueries = Subqueries::of(&QuerySource::SingleRow, arguments);
    let percentage = evaluate_numeric(env, cte_context, &subqueries, row, rate)?;
    let percentage = SamplePercentage::new(percentage).map_err(|_| invalid_percentage())?;
    let seed = match repeatable {
        Some(expression) => evaluate_numeric(env, cte_context, &subqueries, row, expression)?,
        None => random_seed(),
    };
    let method = match method {
        TableSampleMethod::Bernoulli => SampleMethod::Bernoulli,
        TableSampleMethod::System => SampleMethod::System,
    };
    let policy = TableSamplePolicy::new(method, percentage, seed);
    let (batches, text_fields) =
        execute_query_source(env, source, cte_context, qualify, None, None)?;
    let mut ordinal = 0_u32;
    let rows_per_block = NonZeroU32::new(
        u32::try_from(super::batch::DEFAULT_BATCH_SIZE)
            .unwrap_or(u32::MAX)
            .max(1),
    )
    .expect("the sample block size is positive");
    let mut sampled = cassie_runtime::accounted::AccountedVec::try_new(env.controls)?;
    for row in batches.into_iter().flatten() {
        check_timeout(env.controls)?;
        ordinal = ordinal.checked_add(1).ok_or_else(|| {
            cassie_runtime::CassieError::ResourceLimit(
                "TABLESAMPLE row ordinal exceeds the supported range".into(),
            )
        })?;
        let ordinal = NonZeroU32::new(ordinal).expect("the row ordinal starts at one");
        let selected = policy.selects(ordinal, rows_per_block, |bytes| {
            crate::executor::filter::hash_functions::hash_bytes(bytes, 0).1
        });
        if selected {
            sampled.try_push_with(0, || row)?;
        }
    }
    check_timeout(env.controls)?;
    let (mut sampled, reservation) = sampled.into_parts();
    let reservation = std::sync::Arc::new(reservation);
    for row in &mut sampled {
        let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = owned.retain_operator_memory(env.controls, std::sync::Arc::clone(&reservation))?;
    }
    Ok((vec![sampled], text_fields))
}

fn evaluate_numeric(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    subqueries: &Subqueries<'_>,
    row: &BatchRow,
    expression: &Expr,
) -> Result<f64, QueryError> {
    let value = super::super::exists_phase::evaluate(env, ctes, subqueries, row, expression, None)?;
    match value {
        Value::Int64(value) => value.to_string().parse::<f64>().map_err(|_| {
            cassie_runtime::CassieError::InvalidParameterValue(
                "TABLESAMPLE argument must be numeric".into(),
            )
            .into()
        }),
        Value::Float64(value) => Ok(value),
        Value::Typed(TypedValue::Real(value)) => Ok(f64::from(value)),
        Value::Typed(TypedValue::Numeric(value)) => Ok(value.to_f64()),
        Value::Null => Err(cassie_runtime::CassieError::InvalidParameterValue(
            "TABLESAMPLE argument must not be null".into(),
        )
        .into()),
        _ => Err(cassie_runtime::CassieError::InvalidParameterValue(
            "TABLESAMPLE argument must be numeric".into(),
        )
        .into()),
    }
}

fn invalid_percentage() -> QueryError {
    cassie_runtime::CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
        "2202H",
        "TABLESAMPLE percentage must be between 0 and 100",
    )))
    .into()
}

fn random_seed() -> f64 {
    let mut bytes = [0_u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        return f64::from_bits(u64::from_ne_bytes(bytes));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let fallback = nanos ^ u128::from(std::process::id());
    f64::from_bits(u64::try_from(fallback).unwrap_or_default())
}
