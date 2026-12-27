//! Per-row conversion of decoded COPY fields into document payloads.

use super::{copy_value_to_json, CopyColumn, CopyIngestOptions, CopySkippedRow};
use crate::types::{enum_type::ENUM_STORAGE_KEY, DataType, EnumValue};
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
                row_id = Some(value.ok_or_else(|| {
                    CassieError::Parse(format!("COPY row {line} has NULL row id"))
                })?);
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
                let diagnostic_memory = if options.on_error_ignore {
                    Some(controls.reserve_query_memory(value.as_ref().map_or(0, String::len))?)
                } else {
                    None
                };
                let source_value = diagnostic_memory.as_ref().and(value.as_ref()).cloned();
                match copy_field(value, field, options.allow_scalar_enum, controls) {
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
) -> Result<(serde_json::Value, Option<QueryMemoryReservation>), CassieError> {
    match (&field.data_type, value.as_deref()) {
        (DataType::Enum(descriptor), Some(label))
            if allow_scalar_enum && field.domain.is_none() =>
        {
            let member = EnumValue::parse_label(descriptor, label)
                .map_err(|error| crate::executor::filter::enum_cast::input_diagnostic(&error))?;
            let memory = controls.reserve_query_memory(
                std::mem::size_of::<serde_json::Value>()
                    + cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
                    + ENUM_STORAGE_KEY.len(),
            )?;
            Ok((member.to_storage_json(), Some(memory)))
        }
        _ => copy_value_to_json(value, field, controls),
    }
}

fn is_copy_input_error(error: &CassieError) -> bool {
    error.descriptor().sql_state.starts_with("22")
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
