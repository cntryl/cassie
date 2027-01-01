//! Flat primitive VALUES rows with admitted buffers and per-expression scratch.

use super::{
    batch, check_timeout, settle_batches, BatchRow, Expr, QueryError, SourceExecution,
    SourceExecutionEnv, Value,
};
use crate::types::ColumnName;
use cassie_runtime::memory::retained::{add, lookup_bytes, mul, value_clone_bytes};
use std::mem::size_of;
use std::sync::Arc;

#[cfg(test)]
#[path = "source_values_json_delete_tests.rs"]
mod json_delete_tests;

#[cfg(test)]
thread_local! {
    static CANCEL_AFTER_VALUE: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn cancel_after_value_once(handle: cassie_runtime::controls::QueryCancellationHandle) {
    CANCEL_AFTER_VALUE.with(|slot| *slot.borrow_mut() = Some(handle));
}

pub(super) fn execute_single_row(env: &SourceExecutionEnv<'_>) -> SourceExecution {
    let mut batches = batch::chunk_rows(vec![BatchRow::new(Vec::new())], batch::DEFAULT_BATCH_SIZE);
    settle_batches(env.controls, &mut batches)?;
    Ok((batches, Vec::new()))
}

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    rows: &[Vec<Expr>],
    ctes: &super::CteContext,
    outer_row: Option<&BatchRow>,
    row_budget: Option<usize>,
) -> SourceExecution {
    check_timeout(env.controls)?;
    let count = rows.len().min(row_budget.unwrap_or(rows.len()));
    let mut memory = env.controls.reserve_query_memory(add(
        size_of::<Vec<BatchRow>>()
            + size_of::<cassie_runtime::controls::QueryMemoryReservation>()
            + 2 * size_of::<usize>(),
        mul(count, size_of::<BatchRow>())?,
    )?)?;
    let semantic_types = semantic_types(rows, count, env, &mut memory)?;
    let width = rows.iter().take(count).map(Vec::len).max().unwrap_or(0);
    memory.try_grow(mul(
        width,
        size_of::<ColumnName>() + ColumnName::text_bytes(26),
    )?)?;
    let names = (1..=width)
        .map(|position| ColumnName::from(format!("column{position}")))
        .collect::<Vec<_>>();
    let empty = BatchRow::from_projected_values(Vec::new());
    let outer_row = outer_row.unwrap_or(&empty);
    let mut output = Vec::with_capacity(count);
    for expressions in rows.iter().take(count) {
        check_timeout(env.controls)?;
        let names_bytes = mul(expressions.len(), 26)?;
        memory.try_grow(add(
            mul(expressions.len(), size_of::<(ColumnName, Value)>())?,
            add(names_bytes, lookup_bytes(expressions.len(), names_bytes)?)?,
        )?)?;
        let mut values = Vec::with_capacity(expressions.len());
        for (index, expression) in expressions.iter().enumerate() {
            check_timeout(env.controls)?;
            let scratch = env.controls.reserve_query_memory(scratch_bytes(
                expression,
                env.params,
                Some(outer_row),
            )?)?;
            let evaluation = super::filter::EvaluationMemory::new(env.controls)?;
            let value = super::source_set_function::argument_value(
                env,
                expression,
                outer_row,
                ctes,
                &evaluation,
            )?;
            #[cfg(test)]
            CANCEL_AFTER_VALUE.with(|slot| {
                if let Some(handle) = slot.borrow_mut().take() {
                    handle.cancel();
                }
            });
            check_timeout(env.controls)?;
            memory.try_grow(value_clone_bytes(&value)?)?;
            values.push((names[index].clone(), value));
            drop(evaluation);
            drop(scratch);
        }
        output.push(
            BatchRow::from_projected_values(values)
                .with_optional_data_types(semantic_types.clone()),
        );
    }
    check_timeout(env.controls)?;
    let memory = Arc::new(memory);
    for row in &mut output {
        let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = owned.with_query_memory(Some(Arc::clone(&memory)));
    }
    Ok((vec![output], Vec::new()))
}

fn semantic_types(
    rows: &[Vec<Expr>],
    count: usize,
    env: &SourceExecutionEnv<'_>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<Option<Arc<Vec<crate::types::DataType>>>, QueryError> {
    let needs_types = count > 0
        && rows.iter().flatten().any(|expr| {
            expr.any_descendant_or_self(&mut |expr| {
                if let Expr::Function(function) = expr {
                    if crate::sql::functions::function(&function.name).is_some_and(|metadata| {
                        metadata
                            .return_type
                            .fixed_type()
                            .as_ref()
                            .is_some_and(crate::executor::semantic::jsonb_type)
                    }) || env
                        .user_functions
                        .get(&function.name)
                        .is_some_and(|metadata| {
                            crate::executor::semantic::jsonb_type(&metadata.return_type)
                        })
                    {
                        return true;
                    }
                }
                matches!(expr, Expr::Cast { data_type, .. } if data_type.travels_with_rows())
            })
        });
    if !needs_types {
        return Ok(None);
    }
    let width = rows.first().map_or(0, Vec::len);
    memory.try_grow(add(
        size_of::<Vec<crate::types::DataType>>() + 2 * size_of::<usize>(),
        mul(
            width,
            size_of::<crate::types::FieldSchema>() + size_of::<crate::types::DataType>() + 26,
        )?,
    )?)?;
    let schema = crate::sql::binder::values::schema(rows, env.user_functions, &[])?;
    Ok(Some(Arc::new(
        schema
            .fields
            .into_iter()
            .map(|field| field.data_type)
            .collect(),
    )))
}

/// The scratch that evaluating `expression` over `row` takes. Without a row it
/// is only planned: the columns it reads are not known yet and take none.
pub(in crate::executor::execution) fn scratch_bytes(
    expression: &Expr,
    params: &[Value],
    row: Option<&BatchRow>,
) -> Result<usize, QueryError> {
    let own = match expression {
        Expr::StringLiteral(text) => text.len(),
        Expr::Param(index) => params.get(*index).map_or(Ok(0), value_clone_bytes)?,
        // The value is there with its blanks and is not padded again.
        Expr::Cast {
            identity: crate::sql::ast::CastIdentity::Carried,
            ..
        } => 0,
        Expr::Cast {
            data_type:
                crate::types::DataType::Char {
                    length: Some(length),
                },
            ..
        } => mul(
            usize::try_from(*length).map_err(|_| {
                cassie_runtime::CassieError::ResourceLimit("VALUES character width overflow".into())
            })?,
            4,
        )?,
        Expr::Function(_) => 64,
        Expr::Column(name) => match row {
            Some(row) => {
                let value = row
                    .get(name)
                    .ok_or_else(|| cassie_runtime::CassieError::UndefinedColumn(name.clone()))?;
                value_clone_bytes(value)?
            }
            None => 0,
        },
        _ => 0,
    };
    // Primitive casts/comparisons may retain input, scalar and output carriers
    // together. Integer/float formatting and cast diagnostics fit the fixed tail.
    let mut total = add(mul(own, 32)?, 1024)?;
    expression.try_visit_children(|child| {
        total = add(total, scratch_bytes(child, params, row)?)?;
        Ok::<_, QueryError>(())
    })?;
    Ok(total)
}
