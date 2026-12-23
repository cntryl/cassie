//! Owned candidates survive a unique-owner wait without reevaluating SQL expressions.
use super::{Cassie, CassieSession, CollectionSchema, FunctionMeta, HashMap, QueryError, Value};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::QueryResult;

pub(in crate::executor::execution) struct WaitingInsert {
    schema: CollectionSchema,
    has_exists_returning: bool,
    returning_read_controls: Option<QueryExecutionControls>,
    payloads: Payloads,
}
impl WaitingInsert {
    pub(in crate::executor::execution) fn payloads(&self) -> &[serde_json::Value] {
        &self.payloads.rows
    }
}

/// Candidate rows charged for what they hold. Each one's share is given back
/// when it is handed to the writer, which charges it to the transaction.
struct Payloads {
    rows: Vec<serde_json::Value>,
    memory: QueryMemoryReservation,
}

impl Payloads {
    fn try_new(controls: &QueryExecutionControls) -> Result<Self, cassie_runtime::CassieError> {
        Ok(Self {
            rows: Vec::new(),
            memory: controls.reserve_query_memory(0)?,
        })
    }

    /// Adds the row `build` returns, admitted at `bound` bytes until its size
    /// is known.
    fn try_push(
        &mut self,
        bound: usize,
        build: impl FnOnce() -> Result<serde_json::Value, cassie_runtime::CassieError>,
    ) -> Result<(), cassie_runtime::CassieError> {
        cassie_runtime::memory::owned::grow_vec(&mut self.rows, 1, &mut self.memory)?;
        let held = self.memory.bytes();
        self.memory.try_grow(bound)?;
        let payload = build()?;
        let actual = add(held, retained_bytes(&payload)?)?;
        if actual > self.memory.bytes() {
            self.memory.try_grow(actual - self.memory.bytes())?;
        }
        self.memory.shrink_to(actual);
        self.rows.push(payload);
        Ok(())
    }

    fn into_iter(self) -> impl Iterator<Item = Result<serde_json::Value, QueryError>> {
        let Self { rows, mut memory } = self;
        rows.into_iter().map(move |payload| {
            let left = memory.bytes().saturating_sub(retained_bytes(&payload)?);
            memory.shrink_to(left);
            Ok(payload)
        })
    }
}

fn retained_bytes(payload: &serde_json::Value) -> Result<usize, cassie_runtime::CassieError> {
    cassie_core::request::accounted::json::retained_bytes(payload)
        .map_err(cassie_runtime::CassieError::from)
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
    // A row has at most one entry for each inserted field and each default.
    let mut fixed = add(
        256,
        cassie_core::request::accounted::json::retained_map_bytes(add(
            fields.len(),
            defaults.len(),
        )?)
        .map_err(cassie_runtime::CassieError::from)?,
    )?;
    for constraint in &defaults {
        fixed = add(fixed, add(constraint.field.len(), 128)?)?;
        if let Some(value) = &constraint.default_value {
            fixed = add(fixed, retained_bytes(value)?)?;
        }
    }
    let names = fields
        .iter()
        .try_fold(0, |bytes, field| add(bytes, mul(field.name.len(), 2)?))?;
    let mut payloads = Payloads::try_new(controls)?;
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
        payloads.try_push(variable, || {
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
            cassie_runtime::accounted::json::decoded_text_bytes(text.as_bytes())?,
            text.len(),
        ),
        Value::String(text) => add(mul(text.len(), 2)?, 64),
        Value::Json(value) => mul(retained_bytes(value)?, 2),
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
            payloads: payloads.into_iter(),
        },
    )
}
