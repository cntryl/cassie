//! Finding the existing row an `INSERT ... ON CONFLICT` proposal conflicts with.

use super::{json_to_value, Cassie, CassieSession, CollectionSchema, HashMap, QueryError, Value};
use crate::app::UniqueRule;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};

/// The row that already holds a key which the `ON CONFLICT` clause watches.
pub(super) fn find_insert_conflict_row_id(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    payload: &serde_json::Value,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<Option<String>, QueryError> {
    let Some(on_conflict) = statement.on_conflict.as_ref() else {
        return Ok(None);
    };
    let _workspace = reserve_key_workspace(payload, schema, controls)?;
    let rules = cassie.unique_rules(session, &statement.table)?;
    for rule in rules.iter().filter(|rule| is_arbiter(on_conflict, rule)) {
        let Some(key) = rule.key_of(payload)? else {
            continue;
        };
        let owner = cassie.unique_key_owner(session, &statement.table, rule, &key, None)?;
        if owner.is_some() {
            return Ok(owner);
        }
    }
    Ok(None)
}

/// Whether the `ON CONFLICT` clause watches the keys of `rule`.
pub(super) fn is_arbiter(
    on_conflict: &crate::sql::ast::InsertConflictClause,
    rule: &UniqueRule,
) -> bool {
    match on_conflict.constraint.as_deref() {
        Some(index) => rule.is_index(index),
        None => {
            on_conflict.target_fields.is_empty()
                || rule.compares_columns(&on_conflict.target_fields)
        }
    }
}

/// Admits the memory that deriving the proposal's keys can take: a copy of the
/// row, and for some types much more than the value's own text.
pub(super) fn reserve_key_workspace(
    payload: &serde_json::Value,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<QueryMemoryReservation, QueryError> {
    controls.check_interruption()?;
    let mut bytes = cassie_runtime::accounted::json::retained_bytes(payload)?;
    for field in &schema.fields {
        if let Some(value) = payload.get(&field.name) {
            bytes = cassie_runtime::memory::retained::add(
                bytes,
                key_workspace_bytes(value, field.data_type.flattened())?,
            )?;
        }
    }
    Ok(controls.reserve_query_memory(bytes)?)
}

fn key_workspace_bytes(
    value: &serde_json::Value,
    data_type: &crate::types::DataType,
) -> Result<usize, QueryError> {
    use crate::types::{extended::ExtendedType, DataType};
    use cassie_runtime::memory::retained::{add, mul};

    let carrier = value
        .as_str()
        .or_else(|| value.as_number().map(serde_json::Number::as_str));
    let workspace = match (data_type, carrier) {
        (DataType::Extended(ExtendedType::Numeric(_)), Some(text)) => {
            // The numeric cast bound includes exponent/radix expansion. Here
            // the carrier, parser limbs, normalized coefficient, and printable
            // negative or positive key can overlap during the rewrite.
            mul(
                cassie_runtime::memory::retained::numeric_input_bytes(text)?,
                8,
            )?
        }
        (data_type, Some(text))
            if matches!(data_type, DataType::Extended(ExtendedType::Real))
                || matches!(data_type, DataType::Float) && value.is_number()
                || matches!(
                    data_type,
                    DataType::Char { .. } | DataType::Date | DataType::Timestamp
                ) && value.is_string() =>
        {
            add(mul(text.len(), 4)?, 256)?
        }
        _ => 0,
    };
    Ok(workspace)
}

pub(super) struct ExcludedArgs {
    pub(super) values: HashMap<String, Value>,
    _memory: cassie_runtime::controls::QueryMemoryReservation,
}

pub(super) fn excluded_local_args(
    payload: &serde_json::Value,
    schema: &CollectionSchema,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<ExcludedArgs, QueryError> {
    use cassie_runtime::memory::retained::{add, serialized_json_bytes};
    controls.check_interruption()?;
    let object = payload.as_object();
    let mut bytes = 0;
    if let Some(object) = object {
        for (field, value) in object {
            bytes = add(
                bytes,
                add(
                    excluded_entry_bytes(field)?,
                    cassie_runtime::accounted::json::serialized_decode_bytes(
                        serialized_json_bytes(value)?,
                    )?,
                )?,
            )?;
        }
        for field in schema
            .fields
            .iter()
            .filter(|field| !object.contains_key(&field.name))
        {
            bytes = add(bytes, excluded_entry_bytes(&field.name)?)?;
        }
    }
    let memory = controls.reserve_query_memory(bytes)?;
    let values = cassie_mutations::build_excluded_arguments(
        payload,
        &schema.fields,
        |field| field.name.as_str(),
        |field| &field.data_type,
        |value, declared| match declared {
            // A composite column keeps its typed record, so `EXCLUDED.c`
            // assigns and `(EXCLUDED.c).field` selects like the stored row. A
            // date or time keeps its type, so it converts like the stored one.
            Some(data_type)
                if matches!(
                    data_type.flattened(),
                    crate::types::DataType::Composite(_) | crate::types::DataType::Array(_)
                ) || crate::types::stored_text::follows_session(data_type) =>
            {
                crate::executor::scan::json_to_typed_value(value, data_type.flattened())
            }
            Some(data_type)
                if data_type.is_json() && crate::types::json::requires_document_carrier(value) =>
            {
                Value::Json(value.clone())
            }
            _ => json_to_value(value),
        },
    );
    Ok(ExcludedArgs {
        values,
        _memory: memory,
    })
}

fn excluded_entry_bytes(field: &str) -> Result<usize, cassie_runtime::CassieError> {
    use cassie_runtime::memory::retained::{add, mul};
    add(
        mul(field.len(), 6)?,
        std::mem::size_of::<(String, Value)>() * 4 + 64,
    )
}

#[cfg(test)]
#[path = "insert_excluded_tests.rs"]
mod tests;
