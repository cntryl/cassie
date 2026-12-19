//! Owned candidates survive a unique-owner wait without reevaluating SQL expressions.
use super::{Cassie, CassieSession, CollectionSchema, FunctionMeta, HashMap, QueryError, Value};
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::QueryResult;

pub(in crate::executor::execution) struct WaitingInsert {
    schema: CollectionSchema,
    has_exists_returning: bool,
    returning_read_controls: Option<QueryExecutionControls>,
    payloads: AccountedVec<serde_json::Value>,
}
impl WaitingInsert {
    pub(in crate::executor::execution) fn payloads(&self) -> &[serde_json::Value] {
        self.payloads.as_slice()
    }
}

pub(in crate::executor::execution) fn prepare_waiting_insert(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<WaitingInsert, QueryError> {
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        cassie_runtime::CassieError::CollectionNotFound(statement.table.to_string())
    })?;
    let (has_exists_returning, returning_read_controls) =
        super::prepare_insert_returning_read_controls(
            cassie,
            Some(session),
            &statement.returning,
            controls,
        )?;
    let (fields, rows) = super::prepare_insert_source_rows(
        cassie,
        Some(session),
        statement,
        params,
        functions,
        &schema,
        returning_read_controls.as_ref().unwrap_or(controls),
    )?;
    let defaults = cassie.catalog.get_constraints(&statement.table);
    let mut fixed = add(
        256,
        mul(
            fields.len(),
            cassie_core::request::accounted::json::JSON_MAP_ENTRY_BYTES,
        )?,
    )?;
    for constraint in &defaults {
        fixed = add(fixed, add(constraint.field.len(), 128)?)?;
        if let Some(value) = &constraint.default_value {
            fixed = add(
                fixed,
                cassie_core::request::accounted::json::retained_bytes(value)
                    .map_err(cassie_runtime::CassieError::from)?,
            )?;
        }
    }
    let names = fields
        .iter()
        .try_fold(0, |bytes, field| add(bytes, mul(field.name.len(), 2)?))?;
    let mut payloads = AccountedVec::try_new(controls)?;
    for row in rows.rows() {
        controls.check_interruption()?;
        let variable = row
            .iter()
            .zip(fields.iter())
            .try_fold(add(fixed, names)?, |bytes, (cell, field)| {
                let Some(value) = cell.as_value() else {
                    return Ok(bytes);
                };
                add(bytes, value_bytes(value, &field.data_type)?)
            })?
            .saturating_sub(std::mem::size_of::<serde_json::Value>());
        payloads.try_push_with_result(variable, || {
            let payload =
                super::cells::payload(cassie, Some(session), &statement.table, &fields, row)
                    .map_err(cassie_runtime::CassieError::from)?;
            cassie.prepare_upsert_candidate(&statement.table, payload)
        })?;
    }
    Ok(WaitingInsert {
        schema,
        has_exists_returning,
        returning_read_controls,
        payloads,
    })
}

fn value_bytes(
    value: &Value,
    data_type: &crate::types::DataType,
) -> Result<usize, cassie_runtime::CassieError> {
    use crate::types::{extended::numeric::Numeric, typed::TypedValue};
    match value {
        Value::String(text) if data_type.is_json() => add(
            cassie_runtime::accounted::json::serialized_decode_bytes(text.len())?,
            text.len(),
        ),
        Value::String(text) => add(mul(text.len(), 2)?, 64),
        Value::Json(value) => mul(
            cassie_core::request::accounted::json::retained_bytes(value)
                .map_err(cassie_runtime::CassieError::from)?,
            2,
        ),
        Value::Typed(TypedValue::Numeric(Numeric::Finite { mantissa, scale })) => add(
            usize::try_from(mantissa.bits()).unwrap_or(usize::MAX),
            add(*scale as usize, 32)?,
        ),
        Value::Typed(value) => add(mul(value.heap_bytes(), 2)?, 256),
        Value::Vector(value) => add(mul(value.values.len(), 16)?, 16),
        _ => Ok(64),
    }
}

pub(in crate::executor::execution) fn execute_prepared_insert(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &crate::sql::ast::InsertStatement,
    params: &[Value],
    functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    prepared: WaitingInsert,
) -> Result<QueryResult, QueryError> {
    let WaitingInsert {
        schema,
        has_exists_returning,
        returning_read_controls,
        payloads,
    } = prepared;
    let (rows, _memory) = payloads.into_parts();
    super::execute_insert_payloads(
        cassie,
        Some(session),
        statement,
        params,
        functions,
        controls,
        super::InsertPayloads {
            schema,
            has_exists_returning,
            returning_read_controls,
            payloads: rows.into_iter().map(Ok),
        },
    )
}
