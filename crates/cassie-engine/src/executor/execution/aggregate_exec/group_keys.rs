//! Admit both the independently owned GROUP BY values and normalized comparison key.
use crate::types::ColumnName;
use std::mem::size_of;

use super::{
    check_timeout, filter, group_expr_name, state_input, AggregateExecutionContext, BatchRow, Expr,
    QueryError, SemanticKey, Value,
};
use crate::executor::semantic::SemanticValue;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use cassie_runtime::CassieError;

pub(super) struct KeyBuffer<T> {
    pub(super) values: Vec<T>,
    pub(super) memory: QueryMemoryReservation,
}

impl<T> KeyBuffer<T> {
    pub(super) fn new(context: &AggregateExecutionContext<'_>) -> Result<Self, QueryError> {
        let admission = context.controls.reserve_query_memory(0)?;
        let (values, memory) = try_reserve_vec(context.plan.group_by.len(), &admission)?;
        Ok(Self { values, memory })
    }
}

pub(super) type GroupValues = KeyBuffer<(ColumnName, Value)>;

pub(super) fn group_values(
    row: Option<&BatchRow>,
    context: &AggregateExecutionContext<'_>,
) -> Result<GroupValues, QueryError> {
    let mut keys = GroupValues::new(context)?;
    let projection = filter::evaluation::ProjectionValueContext {
        params: context.params,
        search: context.search_context,
        functions: context.user_functions,
        session: context.session,
        resolver: None,
    };
    for expr in &context.plan.group_by {
        check_timeout(context.controls)?;
        let bound = match expr {
            Expr::Column(name) => name.len(),
            _ => mul(
                32,
                add(
                    size_of::<Expr>(),
                    crate::sql::parse_analysis::expression_clone_bytes(expr, 0, context.controls)?,
                )?,
            )?,
        };
        let mut name_memory = keys.memory.try_sibling(bound)?;
        let name = group_expr_name(expr);
        if name.capacity() > name_memory.bytes() {
            return Err(CassieError::ResourceLimit(
                "group expression name exceeded its admission".into(),
            )
            .into());
        }
        name_memory.shrink_to(name.capacity());

        let value_memory = filter::EvaluationMemory::new(context.controls)?;
        let value = if let Some(row) = row {
            if let Some(value) = state_input::stored_json_column_value_ref(row, expr) {
                value_memory.grow(value_clone_bytes(value)?)?;
                value.clone()
            } else {
                filter::evaluation::evaluate_projection_value_with_owners(
                    row,
                    expr,
                    &projection,
                    context.controls,
                    Some(&value_memory),
                    Some(&value_memory),
                )?
            }
        } else {
            Value::Null
        };
        let bytes = value_clone_bytes(&value)?;
        if bytes > value_memory.bytes() {
            value_memory.grow(bytes - value_memory.bytes())?;
        }
        value_memory.shrink_to(bytes);
        keys.memory.absorb(name_memory);
        keys.memory.absorb(value_memory.into_reservation());
        keys.values.push((name.into(), value));
    }
    Ok(keys)
}

pub(super) fn group_signature(
    values: &GroupValues,
    row: &BatchRow,
    context: &AggregateExecutionContext<'_>,
) -> Result<(QueryMemoryReservation, SemanticKey), QueryError> {
    let mut parts = KeyBuffer::<SemanticValue>::new(context)?;
    for (expr, (_, value)) in context.plan.group_by.iter().zip(&values.values) {
        check_timeout(context.controls)?;
        let (part, memory) = crate::executor::sort::key_part::convert_group_key(
            row,
            expr,
            value,
            context.user_functions,
            context.controls,
        )?;
        parts.memory.absorb(memory);
        parts.values.push(part);
    }
    Ok((
        parts.memory,
        SemanticKey::from_semantic_values(parts.values),
    ))
}
