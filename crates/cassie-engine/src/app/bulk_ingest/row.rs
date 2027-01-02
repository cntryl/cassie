//! Per-row conversion of decoded COPY fields into document payloads.

use super::{copy_value_to_json, Cassie, CopyColumn, CopyIngestOptions, CopySkippedRow};
use crate::types::{enum_type::ENUM_STORAGE_KEY, DataType, EnumInputError, EnumRef, EnumValue};
use cassie_catalog::FieldMeta;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;

pub(super) struct CopyInputRow<'a> {
    pub(super) row_id: Option<String>,
    pub(super) payload: serde_json::Map<String, serde_json::Value>,
    pub(super) explicit_json_nulls: Vec<&'a str>,
    pub(super) memory: QueryMemoryReservation,
}

pub(super) enum CopyRowOutcome<'a> {
    Accepted(CopyInputRow<'a>),
    Skipped(CopySkippedRow),
}

pub(super) fn convert_copy_row<'a>(
    columns: &'a [CopyColumn],
    row: Vec<Option<String>>,
    line: usize,
    options: CopyIngestOptions<'_>,
    controls: &QueryExecutionControls,
) -> Result<CopyRowOutcome<'a>, CassieError> {
    if row.len() > columns.len() {
        return Err(DiagnosticError::new("22P04", "extra data after last expected column").into());
    }

    let mut row_id = None;
    let mut payload = serde_json::Map::new();
    let mut explicit_json_nulls = Vec::new();
    let mut memory = controls.reserve_query_memory(0)?;
    let mut null_memory = controls.reserve_query_memory(0)?;
    let mut values = row.into_iter();
    for column in columns {
        let Some(value) = values.next() else {
            return Err(DiagnosticError::new(
                "22P04",
                format!("missing data for column \"{}\"", copy_column_name(column)),
            )
            .into());
        };
        match column {
            CopyColumn::RowId => {
                let value = value.ok_or_else(|| {
                    CassieError::Parse(format!("COPY row {line} has NULL row id"))
                })?;
                // A storage key cannot hold an empty id: scans skip such a row.
                if value.is_empty() {
                    return Err(CassieError::Parse(format!(
                        "COPY row {line} has an empty row id"
                    )));
                }
                row_id = Some(value);
            }
            CopyColumn::Field(field) => {
                if options
                    .default_marker
                    .is_some_and(|marker| value.as_deref() == Some(marker))
                {
                    continue;
                }
                if value.is_none() && matches!(field.data_type, DataType::Json | DataType::Jsonb) {
                    cassie_runtime::memory::owned::grow_vec(
                        &mut explicit_json_nulls,
                        1,
                        &mut null_memory,
                    )?;
                    explicit_json_nulls.push(field.name.as_str());
                    continue;
                }
                let mut diagnostic_memory = if options.on_error_ignore {
                    Some(controls.reserve_query_memory(value.as_ref().map_or(0, String::len))?)
                } else {
                    None
                };
                let source_value = diagnostic_memory.as_ref().and(value.as_ref()).cloned();
                match copy_field(
                    value,
                    field,
                    options.allow_scalar_enum,
                    controls,
                    diagnostic_memory.as_mut(),
                ) {
                    Ok((value, field_memory)) => {
                        if let Some(field_memory) = field_memory {
                            memory.absorb(field_memory);
                        }
                        memory.try_grow(
                            cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
                                .saturating_add(field.name.len()),
                        )?;
                        payload.insert(field.name.clone(), value);
                    }
                    Err(error) if options.on_error_ignore && is_copy_input_error(&error) => {
                        let mut diagnostic_memory = diagnostic_memory.expect("admitted diagnostic");
                        diagnostic_memory.try_grow(field.name.len().saturating_add(
                            cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES,
                        ))?;
                        return Ok(CopyRowOutcome::Skipped(CopySkippedRow {
                            line,
                            column: field.name.clone(),
                            value: source_value.unwrap_or_default(),
                            error,
                            _memory: diagnostic_memory,
                        }));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    memory.absorb(null_memory);
    Ok(CopyRowOutcome::Accepted(CopyInputRow {
        row_id,
        payload,
        explicit_json_nulls,
        memory,
    }))
}

fn copy_field(
    value: Option<String>,
    field: &FieldMeta,
    allow_scalar_enum: bool,
    controls: &QueryExecutionControls,
    diagnostic_memory: Option<&mut QueryMemoryReservation>,
) -> Result<(serde_json::Value, Option<QueryMemoryReservation>), CassieError> {
    match (&field.data_type, value.as_deref()) {
        (DataType::Enum(descriptor), Some(label))
            if allow_scalar_enum && field.domain.is_none() =>
        {
            let member = copy_enum_label(descriptor, label, controls, diagnostic_memory)?;
            let memory = controls.reserve_query_memory(
                std::mem::size_of::<serde_json::Value>()
                    + cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
                    + ENUM_STORAGE_KEY.len(),
            )?;
            Ok((member.to_storage_json(), Some(memory)))
        }
        _ => {
            let converted = copy_value_to_json(value, field, controls)?;
            if diagnostic_memory.is_some() {
                check_text_of_skippable_row(&converted.0, field, controls)?;
            }
            Ok(converted)
        }
    }
}

/// The conversion takes any text for these types, and the later check of the
/// whole document would end a `COPY` that skips bad rows.
fn check_text_of_skippable_row(
    value: &serde_json::Value,
    field: &FieldMeta,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let (DataType::Uuid | DataType::Char { .. } | DataType::Varchar { .. }, Some(text)) =
        (field.data_type.flattened(), value.as_str())
    else {
        return Ok(());
    };
    let _copy = controls.reserve_query_memory(text.len())?;
    Cassie::stored_field_value(field, value).map(|_| ())
}

fn copy_enum_label(
    descriptor: &EnumRef,
    label: &str,
    controls: &QueryExecutionControls,
    diagnostic_memory: Option<&mut QueryMemoryReservation>,
) -> Result<EnumValue, CassieError> {
    controls.check_interruption()?;
    // The shared enum parser can copy both input strings into its typed error.
    let input_bytes = enum_diagnostic_bytes(descriptor.name.len(), label.len())?;
    let input_memory = controls.reserve_query_memory(input_bytes)?;
    let input_error = match EnumValue::parse_label(descriptor, label) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let (diagnostic, memory) = render_enum_copy_diagnostic(&input_error, input_bytes, controls)?;
    drop(input_error);
    drop(input_memory);
    if let Some(diagnostic_memory) = diagnostic_memory {
        diagnostic_memory.absorb(memory);
    }
    Err(diagnostic)
}

fn render_enum_copy_diagnostic(
    error: &EnumInputError,
    input_bytes: usize,
    controls: &QueryExecutionControls,
) -> Result<(CassieError, QueryMemoryReservation), CassieError> {
    const MESSAGE_OVERHEAD: usize = "unsafe use of new value \"\" of enum type ".len();
    controls.check_interruption()?;
    let hint_bytes = error.hint().map_or(0, str::len);
    let bytes = enum_diagnostic_bytes(
        input_bytes,
        MESSAGE_OVERHEAD + hint_bytes + std::mem::size_of::<DiagnosticError>(),
    )?;
    let mut memory = controls.reserve_query_memory(bytes)?;
    let diagnostic = crate::executor::filter::enum_cast::input_diagnostic(error);
    let retained = diagnostic.message.capacity()
        + diagnostic.hint.as_ref().map_or(0, String::capacity)
        + std::mem::size_of::<DiagnosticError>();
    if retained > memory.bytes() {
        return Err(CassieError::ResourceLimit(
            "enum COPY diagnostic exceeded admitted capacity".into(),
        ));
    }
    memory.shrink_to(retained);
    Ok((diagnostic.into(), memory))
}

fn enum_diagnostic_bytes(prefix: usize, suffix: usize) -> Result<usize, CassieError> {
    prefix
        .checked_add(suffix)
        .ok_or_else(|| CassieError::ResourceLimit("enum COPY diagnostic size overflow".into()))
}

fn is_copy_input_error(error: &CassieError) -> bool {
    match error {
        CassieError::Diagnostic(diagnostic) => diagnostic.sql_state.starts_with("22"),
        _ => error.sql_state().starts_with("22"),
    }
}

fn copy_column_name(column: &CopyColumn) -> &str {
    match column {
        CopyColumn::RowId => "_id",
        CopyColumn::Field(field) => field.name.as_str(),
    }
}

#[cfg(test)]
#[path = "row_tests.rs"]
mod tests;
