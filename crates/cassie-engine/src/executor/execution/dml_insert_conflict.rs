//! Finding the existing row an `INSERT ... ON CONFLICT` proposal conflicts with.

use super::{json_to_value, Cassie, CassieSession, CollectionSchema, HashMap, QueryError, Value};
use crate::midge::scalar_expression;

enum TargetIndexLookup {
    NoIndex,
    Resolved(Option<String>),
}

fn find_target_field_conflict_row_id(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    target_fields: &[String],
    payload: &serde_json::Value,
    schema: &CollectionSchema,
) -> Result<Option<String>, QueryError> {
    if target_fields.iter().any(|field| {
        cassie
            .catalog
            .field_type(table, field)
            .is_some_and(|kind| kind.flattened() == &crate::types::DataType::Jsonb)
    }) {
        return match find_target_fields_by_unique_index(
            cassie,
            session,
            table,
            target_fields,
            payload,
            schema,
        )? {
            TargetIndexLookup::Resolved(id) => Ok(id),
            TargetIndexLookup::NoIndex => Ok(None),
        };
    }
    let object = conflict_payload_fields(payload)?;
    let constraints = cassie.catalog.get_constraints(table);
    let mut indexes = crate::catalog::composite_primary_key_indexes(table, &constraints)
        .into_iter()
        .chain(crate::catalog::composite_unique_indexes(
            table,
            &constraints,
        ))
        .chain(crate::catalog::unique_constraint_indexes(
            table,
            &constraints,
        ))
        .chain(cassie.catalog.list_indexes(table))
        .filter(|index| {
            index.unique
                && index.kind == crate::catalog::IndexKind::Scalar
                && index.predicate.is_none()
                && index.expressions.is_empty()
        });
    if let Some(index) = indexes.find(|index| {
        index.normalized_fields().len() == target_fields.len()
            && index
                .normalized_fields()
                .iter()
                .zip(target_fields)
                .all(|(indexed, targeted)| indexed.eq_ignore_ascii_case(targeted))
    }) {
        let mut key = Vec::with_capacity(target_fields.len());
        for field in &index.normalized_fields() {
            let Some(value) = object.get(field) else {
                return Ok(None);
            };
            if crate::app::field_value_is_sql_null(Some(value), Some(schema), field) {
                return Ok(None);
            }
            key.push(value.clone());
        }
        return find_scalar_index_conflict(cassie, session, table, &index, &key);
    }
    let mut values = Vec::with_capacity(target_fields.len());
    for field in target_fields {
        let Some(value) = object.get(field) else {
            return Ok(None);
        };
        values.push((field.as_str(), value));
    }
    match find_target_fields_by_unique_index(
        cassie,
        session,
        table,
        target_fields,
        payload,
        schema,
    )? {
        TargetIndexLookup::Resolved(id) => return Ok(id),
        TargetIndexLookup::NoIndex => {}
    }
    cassie
        .find_document_id_by_fields(session, table, &values, None)
        .map_err(QueryError::from)
}

fn find_target_fields_by_unique_index(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    target_fields: &[String],
    payload: &serde_json::Value,
    schema: &CollectionSchema,
) -> Result<TargetIndexLookup, QueryError> {
    let row_schema = cassie.midge.row_schema(table).map_err(QueryError::from)?;
    let index = cassie
        .catalog
        .list_indexes(table)
        .into_iter()
        .find(|candidate| {
            candidate.unique
                && candidate.kind == crate::catalog::IndexKind::Scalar
                && candidate.predicate.is_none()
                && candidate.normalized_expressions().is_empty()
                && candidate.normalized_fields().len() == target_fields.len()
                && candidate.normalized_fields().iter().all(|field| {
                    target_fields.iter().any(|target| {
                        crate::sql::ColumnIdentifierPath::stored_field_key(target)
                            == crate::sql::ColumnIdentifierPath::stored_field_key(field)
                    })
                })
        });
    let Some(index) = index else {
        return Ok(TargetIndexLookup::NoIndex);
    };
    if cassie.catalog.index_has_jsonb_keys(&index) {
        return find_expression_index_conflict(
            cassie,
            session,
            table,
            &index,
            payload,
            &row_schema,
        )
        .map(TargetIndexLookup::Resolved);
    }

    let object = conflict_payload_fields(payload)?;
    let mut key = Vec::with_capacity(index.normalized_fields().len());
    for field in &index.normalized_fields() {
        let stored = crate::sql::ColumnIdentifierPath::stored_field_key(field);
        let Some(value) = object.get(stored.as_str()) else {
            return Ok(TargetIndexLookup::Resolved(None));
        };
        if crate::app::field_value_is_sql_null(Some(value), Some(schema), stored.as_str())
            && !index.nulls_not_distinct()
        {
            return Ok(TargetIndexLookup::Resolved(None));
        }
        key.push(crate::midge::adapter::index_key_field_value(
            &row_schema,
            stored.as_str(),
            value,
        ));
    }
    let staged = session.map(|session| {
        session
            .staged_write_snapshot(table)
            .ordered_changes()
            .clone()
    });
    let owner = cassie
        .midge
        .unique_scalar_index_reservation_owner(table, &index, &key)
        .map_err(QueryError::from)?;
    let mut committed_owner_is_visible = staged.is_none();
    if let Some(owner) = owner.as_deref() {
        if let Some(changes) = staged.as_ref() {
            if let Some(change) = changes.get(owner) {
                match change {
                    crate::app::TransactionRowChange::Upsert(payload) => {
                        if target_key_matches(&index, payload, &row_schema, &key) {
                            return Ok(TargetIndexLookup::Resolved(Some(owner.to_owned())));
                        }
                        committed_owner_is_visible = false;
                    }
                    crate::app::TransactionRowChange::Delete => {
                        committed_owner_is_visible = false;
                    }
                }
            } else {
                committed_owner_is_visible = true;
            }
        }
    }
    if let Some(changes) = staged.as_ref() {
        for (id, change) in changes {
            let crate::app::TransactionRowChange::Upsert(payload) = change else {
                continue;
            };
            if target_key_matches(&index, payload, &row_schema, &key) {
                return Ok(TargetIndexLookup::Resolved(Some(id.clone())));
            }
        }
    }
    Ok(TargetIndexLookup::Resolved(
        committed_owner_is_visible.then_some(owner).flatten(),
    ))
}

fn target_key_matches(
    index: &crate::catalog::IndexMeta,
    payload: &serde_json::Value,
    row_schema: &crate::midge::row_blob::RowSchema,
    key: &[serde_json::Value],
) -> bool {
    let Some(object) = payload.as_object() else {
        return false;
    };
    let mut actual = Vec::with_capacity(index.normalized_fields().len());
    for field in &index.normalized_fields() {
        let stored = crate::sql::ColumnIdentifierPath::stored_field_key(field);
        let Some(value) = object.get(stored.as_str()) else {
            return false;
        };
        actual.push(crate::midge::adapter::index_key_field_value(
            row_schema,
            stored.as_str(),
            value,
        ));
    }
    actual.as_slice() == key
}

fn canonical_conflict_probe_payload(
    cassie: &Cassie,
    table: &str,
    payload: &serde_json::Value,
    controls: &crate::runtime::QueryExecutionControls,
) -> Result<crate::runtime::accounted::Accounted<serde_json::Value>, QueryError> {
    use crate::app::CassieError;
    use crate::executor::execution::index_probe_canonicalization::{
        canonicalize_typed_index_probe, probe_field_type,
    };
    use crate::runtime::accounted::json::retained_bytes;

    let mut memory = controls.reserve_query_memory(retained_bytes(payload)?)?;
    let mut canonical = payload.clone();
    if let Some(fields) = canonical.as_object_mut() {
        for (field, value) in fields {
            controls.check_interruption()?;
            let field_key = crate::sql::ColumnIdentifierPath::stored_field_key(field);
            let Some(data_type) = probe_field_type(cassie, table, &field_key) else {
                continue;
            };
            let workspace = conflict_probe_workspace(value, &data_type)?;
            if workspace == 0 {
                continue;
            }
            let before = retained_bytes(value)?;
            let mut scratch = controls.reserve_query_memory(workspace)?;
            canonicalize_typed_index_probe(&data_type, value);
            let after = retained_bytes(value)?;
            if after > scratch.bytes() {
                return Err(CassieError::ResourceLimit(
                    "canonical conflict probe exceeded admitted capacity".into(),
                )
                .into());
            }
            // The field slot belongs to the row's map. Move only the
            // replacement's heap backing from scratch into the retained row.
            let slot = std::mem::size_of::<serde_json::Value>();
            memory.shrink_to(memory.bytes() - (before - slot));
            scratch.shrink_to(after - slot);
            memory.absorb(scratch);
        }
    }
    Ok(crate::runtime::accounted::Accounted::from_admitted(
        canonical, memory,
    ))
}

fn conflict_probe_workspace(
    value: &serde_json::Value,
    data_type: &crate::types::DataType,
) -> Result<usize, QueryError> {
    use crate::executor::retained_memory::{add, mul};
    use crate::types::{extended::ExtendedType, DataType};

    let carrier = value
        .as_str()
        .or_else(|| value.as_number().map(serde_json::Number::as_str));
    let workspace = match (data_type, carrier) {
        (DataType::Extended(ExtendedType::Numeric(_)), Some(text)) => {
            // The numeric cast bound includes exponent/radix expansion. Here
            // the carrier, parser limbs, normalized coefficient, and printable
            // negative or positive key can overlap during the rewrite.
            mul(
                crate::executor::retained_memory::numeric_input_bytes(text)?,
                8,
            )?
        }
        (data_type, Some(text))
            if matches!(data_type, DataType::Extended(ExtendedType::Real))
                || matches!(data_type, DataType::Float) && value.is_number()
                || matches!(data_type, DataType::Date | DataType::Timestamp)
                    && value.is_string() =>
        {
            add(mul(text.len(), 4)?, 256)?
        }
        _ => 0,
    };
    Ok(workspace)
}

pub(super) fn find_insert_conflict_row_id(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::InsertStatement,
    payload: &serde_json::Value,
    schema: &CollectionSchema,
    controls: &crate::runtime::QueryExecutionControls,
) -> Result<Option<String>, QueryError> {
    let Some(on_conflict) = statement.on_conflict.as_ref() else {
        return Ok(None);
    };
    let row_schema = cassie
        .midge
        .row_schema(&statement.table)
        .map_err(QueryError::from)?;
    let canonical_payload =
        canonical_conflict_probe_payload(cassie, &statement.table, payload, controls)?;
    let canonical = canonical_payload.get();

    if let Some(name) = on_conflict.constraint.as_deref() {
        let arbiter = cassie
            .catalog
            .list_indexes(&statement.table)
            .into_iter()
            .find(|index| index.unique && index.name.eq_ignore_ascii_case(name));
        return match arbiter {
            Some(index) => find_expression_index_conflict(
                cassie,
                session,
                &statement.table,
                &index,
                payload,
                &row_schema,
            ),
            None => Ok(None),
        };
    }

    if !on_conflict.target_fields.is_empty() {
        return find_target_field_conflict_row_id(
            cassie,
            session,
            &statement.table,
            &on_conflict.target_fields,
            canonical,
            schema,
        );
    }

    find_any_unique_conflict(
        cassie,
        session,
        &statement.table,
        (canonical, payload),
        schema,
        &row_schema,
    )
}

fn conflict_payload_fields(
    payload: &serde_json::Value,
) -> Result<&serde_json::Map<String, serde_json::Value>, QueryError> {
    payload
        .as_object()
        .ok_or_else(|| QueryError::General("document payload must be an object".to_string()))
}

pub(super) struct ExcludedArgs {
    pub(super) values: HashMap<String, Value>,
    _memory: crate::runtime::QueryMemoryReservation,
}

pub(super) fn excluded_local_args(
    payload: &serde_json::Value,
    schema: &CollectionSchema,
    controls: &crate::runtime::QueryExecutionControls,
) -> Result<ExcludedArgs, QueryError> {
    use crate::executor::retained_memory::{add, serialized_json_bytes};
    controls.check_interruption()?;
    let object = payload.as_object();
    let mut bytes = 0;
    if let Some(object) = object {
        for (field, value) in object {
            bytes = add(
                bytes,
                add(
                    excluded_entry_bytes(field)?,
                    crate::runtime::accounted::json::serialized_decode_bytes(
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
    let mut out = HashMap::new();
    if let Some(object) = object {
        for field in schema
            .fields
            .iter()
            .filter(|field| !object.contains_key(&field.name))
        {
            let key = crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
            out.insert(format!("excluded.{key}"), Value::Null);
        }
        for (field, value) in object {
            let declared = schema
                .fields
                .iter()
                .find(|candidate| candidate.name == *field)
                .map(|candidate| &candidate.data_type);
            let value = match declared {
                // A composite column keeps its typed record, so `EXCLUDED.c`
                // assigns and `(EXCLUDED.c).field` selects like the stored row.
                Some(data_type)
                    if matches!(
                        data_type.flattened(),
                        crate::types::DataType::Composite(_) | crate::types::DataType::Array(_)
                    ) =>
                {
                    crate::executor::scan::json_to_typed_value(value, data_type.flattened())
                }
                Some(data_type)
                    if data_type.is_json()
                        && crate::types::json::requires_document_carrier(value) =>
                {
                    Value::Json(value.clone())
                }
                _ => json_to_value(value),
            };
            let key = crate::sql::ColumnIdentifierPath::from_field_name(field).lookup_key();
            out.insert(format!("excluded.{key}"), value);
        }
    }
    Ok(ExcludedArgs {
        values: out,
        _memory: memory,
    })
}

fn excluded_entry_bytes(field: &str) -> Result<usize, crate::app::CassieError> {
    use crate::executor::retained_memory::{add, mul};
    add(
        mul(field.len(), 6)?,
        std::mem::size_of::<(String, Value)>() * 4 + 64,
    )
}

fn find_scalar_index_conflict(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    index: &crate::catalog::IndexMeta,
    key: &[serde_json::Value],
) -> Result<Option<String>, QueryError> {
    let staged_snapshot = session.map(|session| session.staged_write_snapshot(table));
    let staged_changes = staged_snapshot
        .as_ref()
        .map(crate::app::StagedWriteSnapshot::ordered_changes);

    if let Some(owner_id) = cassie
        .midge
        .unique_scalar_index_reservation_owner(table, index, key)?
    {
        match staged_changes.and_then(|changes| changes.get(&owner_id)) {
            None => return Ok(Some(owner_id)),
            Some(crate::app::TransactionRowChange::Upsert(owner_payload)) => {
                let fields = index.normalized_fields();
                if fields
                    .iter()
                    .zip(key)
                    .all(|(field, value)| owner_payload.get(field) == Some(value))
                {
                    return Ok(Some(owner_id));
                }
            }
            Some(_) => {}
        }
    }

    if let Some(staged_changes) = staged_changes {
        for (row_id, change) in staged_changes {
            if let crate::app::TransactionRowChange::Upsert(payload) = change {
                let fields = index.normalized_fields();
                if fields
                    .iter()
                    .zip(key)
                    .all(|(field, value)| payload.get(field) == Some(value))
                {
                    return Ok(Some(row_id.clone()));
                }
            }
        }
    }

    Ok(None)
}

/// Finds the row an expression unique index says `payload` conflicts with,
/// by reading its committed reservation owner and reconciling staged rows.
pub(super) fn find_expression_index_conflict(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    index: &crate::catalog::IndexMeta,
    payload: &serde_json::Value,
    row_schema: &crate::midge::row_blob::RowSchema,
) -> Result<Option<String>, QueryError> {
    let stored;
    let index = if cassie.catalog.index_has_jsonb_keys(index) {
        stored = cassie.midge.get_index(table, &index.name)?;
        let index = stored.as_ref().unwrap_or(index);
        if cassie.midge.legacy_jsonb_unique_index(index, row_schema)? {
            return Err(QueryError::from(
                cassie_storage::StorageError::LegacyJsonbIndex(index.name.clone()),
            ));
        }
        index
    } else {
        index
    };
    if !scalar_expression::matches_predicate(index, payload, row_schema)? {
        return Ok(None);
    }
    let Some(key) = scalar_expression::key_values(index, payload, row_schema)? else {
        return Ok(None);
    };
    let staged_snapshot = session.map(|session| session.staged_write_snapshot(table));
    let staged_changes = staged_snapshot
        .as_ref()
        .map(crate::app::StagedWriteSnapshot::ordered_changes);
    let committed_owner = cassie
        .midge
        .unique_scalar_index_reservation_owner(table, index, &key)?;

    if let Some(owner_id) = committed_owner.as_ref() {
        match staged_changes.and_then(|changes| changes.get(owner_id)) {
            None => return Ok(Some(owner_id.clone())),
            Some(crate::app::TransactionRowChange::Upsert(owner_payload))
                if expression_index_key_matches(index, owner_payload, row_schema, &key)? =>
            {
                return Ok(Some(owner_id.clone()));
            }
            Some(_) => {}
        }
    }

    if let Some(changes) = staged_changes {
        for (id, change) in changes {
            let crate::app::TransactionRowChange::Upsert(staged_payload) = change else {
                continue;
            };
            if expression_index_key_matches(index, staged_payload, row_schema, &key)? {
                return Ok(Some(id.clone()));
            }
        }
    }
    Ok(None)
}

pub(super) fn expression_index_key_matches(
    index: &crate::catalog::IndexMeta,
    payload: &serde_json::Value,
    row_schema: &crate::midge::row_blob::RowSchema,
    key: &[serde_json::Value],
) -> Result<bool, QueryError> {
    if !scalar_expression::matches_predicate(index, payload, row_schema)? {
        return Ok(false);
    }
    Ok(scalar_expression::key_values(index, payload, row_schema)?.as_deref() == Some(key))
}

/// The first row conflicting on any unique key, for an untargeted
/// `ON CONFLICT`; `payload` is the proposal, `object` its canonical probe form.
fn find_any_unique_conflict(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    (canonical, payload): (&serde_json::Value, &serde_json::Value),
    schema: &CollectionSchema,
    row_schema: &crate::midge::row_blob::RowSchema,
) -> Result<Option<String>, QueryError> {
    let object = conflict_payload_fields(canonical)?;
    let constraints = cassie.catalog.get_constraints(table);
    for constraint in &constraints {
        if !crate::catalog::enforces_single_column_uniqueness(constraint, &constraints) {
            continue;
        }
        let Some(value) = object.get(&constraint.field) else {
            continue;
        };
        if crate::app::field_value_is_sql_null(Some(value), Some(schema), &constraint.field)
            && constraint.unique_null_policy != crate::catalog::UniqueNullPolicy::NotDistinct
        {
            continue;
        }
        match find_target_fields_by_unique_index(
            cassie,
            session,
            table,
            std::slice::from_ref(&constraint.field),
            canonical,
            schema,
        )? {
            TargetIndexLookup::Resolved(Some(id)) => return Ok(Some(id)),
            TargetIndexLookup::Resolved(None) | TargetIndexLookup::NoIndex => {}
        }
    }

    for index in cassie.catalog.list_indexes(table) {
        if !index.unique || index.kind != crate::catalog::IndexKind::Scalar {
            continue;
        }
        let fields = index.normalized_fields();
        if fields.is_empty() || cassie.catalog.index_has_jsonb_keys(&index) {
            if let Some(id) =
                find_expression_index_conflict(cassie, session, table, &index, payload, row_schema)?
            {
                return Ok(Some(id));
            }
            continue;
        }
        let mut complete = true;
        for field in &fields {
            let Some(value) = object.get(field) else {
                complete = false;
                break;
            };
            if crate::app::field_value_is_sql_null(Some(value), Some(schema), field)
                && !index.nulls_not_distinct()
            {
                complete = false;
                break;
            }
        }
        if !complete {
            continue;
        }
        match find_target_fields_by_unique_index(
            cassie, session, table, &fields, canonical, schema,
        )? {
            TargetIndexLookup::Resolved(Some(id)) => return Ok(Some(id)),
            TargetIndexLookup::Resolved(None) | TargetIndexLookup::NoIndex => {}
        }
    }

    Ok(None)
}

#[cfg(test)]
#[path = "insert_excluded_tests.rs"]
mod tests;
