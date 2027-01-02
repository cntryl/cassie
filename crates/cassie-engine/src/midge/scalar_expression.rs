//! Engine evaluation of the expressions stored by scalar indexes.
//!
//! An index key and an index condition are computed from the values that a scan
//! gives a query, in no session. That is why both agree with the query.

use std::collections::{BTreeSet, HashMap};
use std::mem::size_of;
use std::sync::Arc;

use cassie_catalog::FieldMeta;
use cassie_storage::row_blob::RowSchema;
use cassie_storage::{
    ScalarExpressionEvaluationError, ScalarExpressionEvaluator, StorageError, StoredRow,
};

use crate::catalog::IndexMeta;
use crate::executor::batch::BatchRow;
use crate::executor::filter::{self, EvaluationMemory};
use crate::executor::scan::try_json_to_typed_value;
use crate::sql::ast::Expr;
use crate::types::{ColumnName, DataType, FieldSchema, Schema, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;
use cassie_sql::index_sql_spelling::expression_in_sql;
use cassie_storage::adapter::Midge;

struct EngineScalarExpressionEvaluator<'a> {
    index_name: &'a str,
    controls: Option<&'a QueryExecutionControls>,
    memory: Option<&'a EvaluationMemory>,
}

impl ScalarExpressionEvaluator for EngineScalarExpressionEvaluator<'_> {
    type Error = CassieError;

    fn is_jsonb(&self, expression: &str, schema: &RowSchema) -> Result<bool, CassieError> {
        let _scope = if let Some(memory) = self.memory {
            let schema_bytes = schema.fields.iter().try_fold(0, |bytes, field| {
                let type_bytes =
                    cassie_runtime::memory::retained::data_type_clone_bytes(&field.data_type)?;
                add(
                    bytes,
                    add(
                        add(mul(size_of::<FieldSchema>(), 8)?, mul(field.name.len(), 2)?)?,
                        mul(type_bytes, 4)?,
                    )?,
                )
            })?;
            Some(memory.scope(add(mul(expression.len(), 8)?, schema_bytes)?)?)
        } else {
            None
        };
        expression_is_jsonb(expression, schema)
    }

    fn evaluate(&self, stored_expression: &str, row: StoredRow<'_>) -> Result<Value, CassieError> {
        evaluate_expression(
            self.index_name,
            stored_expression,
            row,
            self.controls,
            self.memory,
        )
    }
}

pub(crate) fn key_values(
    index: &IndexMeta,
    payload: &serde_json::Value,
    row_schema: &RowSchema,
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<Option<Vec<serde_json::Value>>, CassieError> {
    if let Some(memory) = memory {
        let field_count = if index.fields.is_empty() {
            usize::from(!index.field.is_empty())
        } else {
            index.fields.len()
        };
        let expression_count = index.expressions.len();
        let component_count = add(field_count, expression_count)?;
        let field_names = if index.fields.is_empty() {
            index.field.len()
        } else {
            index
                .fields
                .iter()
                .try_fold(0, |bytes, field| add(bytes, field.len()))?
        };
        let expression_bytes = index
            .expressions
            .iter()
            .try_fold(0, |bytes, expression| add(bytes, expression.len()))?;
        let metadata_strings = add(mul(field_names, 2)?, mul(expression_bytes, 2)?)?;
        let metadata_slots = mul(
            component_count,
            size_of::<String>() + size_of::<serde_json::Value>() * 3,
        )?;
        // An expression admits its own result.
        let field_values = index
            .normalized_fields()
            .iter()
            .filter_map(|field| payload.get(field))
            .try_fold(0, |bytes, value| {
                add(
                    bytes,
                    cassie_runtime::accounted::json::retained_bytes(value)?,
                )
            })?;
        memory.grow(add(
            add(field_values, metadata_strings)?,
            add(metadata_slots, index.name.len())?,
        )?)?;
    }
    let evaluator = EngineScalarExpressionEvaluator {
        index_name: &index.name,
        controls,
        memory,
    };
    Midge::scalar_index_key_values(index, payload, row_schema, &evaluator).map_err(|error| {
        match error {
            ScalarExpressionEvaluationError::Evaluation(error) => error,
            ScalarExpressionEvaluationError::UnsupportedValue(message) => {
                CassieError::Unsupported(message)
            }
        }
    })
}

pub(crate) fn matches_predicate(
    index: &IndexMeta,
    payload: &serde_json::Value,
    row_schema: &RowSchema,
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<bool, CassieError> {
    Midge::payload_matches_scalar_index_predicate(index, payload, row_schema, |name, raw, row| {
        evaluate_predicate(name, raw, row, controls, memory)
    })
}

/// Render a failed CREATE UNIQUE INDEX from the original row, before key
/// normalization hides display scale or replaces an expression with its key.
pub(crate) fn duplicate_index_diagnostic(index: &IndexMeta, row: StoredRow<'_>) -> StorageError {
    use cassie_catalog::object_identity::quote_identifier;

    let fields = index.normalized_fields();
    let labels =
        fields
            .iter()
            .map(|field| quote_identifier(field))
            .chain(index.expressions.iter().map(|expression| {
                crate::catalog::virtual_views::format_stored_expression(expression)
            }))
            .collect::<Vec<_>>()
            .join(", ");
    let mut values = fields
        .iter()
        .map(|field| duplicate_column_text(row, field))
        .collect::<Vec<_>>();
    for expression in &index.expressions {
        let value = match evaluate_expression(&index.name, expression, row, None, None) {
            Ok(value) => value,
            Err(error) => return StorageError::EngineCallback(Box::new(error)),
        };
        values.push(match value {
            Value::Null => "null".to_owned(),
            Value::Bool(value) => value.to_string(),
            Value::Int64(value) => value.to_string(),
            Value::Float64(value) => value.to_string(),
            Value::String(value) => value,
            Value::Typed(value) => value.text(),
            Value::Json(value) => value.to_string(),
            Value::Array(value) => value.to_nested_json().to_string(),
            Value::Vector(value) => format!("{:?}", value.values),
        });
    }
    let name = crate::catalog::local_name(&index.name).replace('"', "\"\"");
    StorageError::Diagnostic {
        sql_state: "23505",
        message: format!("could not create unique index \"{name}\""),
        detail: Some(format!(
            "Key ({labels})=({}) is duplicated.",
            values.join(", ")
        )),
        hint: None,
    }
}

fn duplicate_column_text(row: StoredRow<'_>, field: &str) -> String {
    let Some(value) = row.payload.get(field) else {
        return "null".to_owned();
    };
    match row
        .schema
        .active_field(field)
        .map(|field| field.data_type.flattened())
    {
        Some(DataType::Array(element)) => {
            let array = cassie_core::types::SqlArray::from_storage_json(value);
            array
                .ok()
                .and_then(|array| cassie_core::types::array_value::format_text(&array, element))
                .unwrap_or_else(|| value.to_string())
        }
        Some(DataType::Jsonb) => {
            cassie_core::types::jsonb_format::format(value).unwrap_or_else(|_| value.to_string())
        }
        _ => value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    }
}

pub(crate) fn storage_expression_is_jsonb(
    raw: &str,
    schema: &RowSchema,
) -> Result<bool, StorageError> {
    expression_is_jsonb(raw, schema).map_err(|error| StorageError::EngineCallback(Box::new(error)))
}

fn expression_is_jsonb(raw: &str, schema: &RowSchema) -> Result<bool, CassieError> {
    let schema = Schema {
        fields: schema
            .fields
            .iter()
            .filter(|field| !field.retired)
            .map(|field| FieldSchema {
                name: field.name.clone(),
                data_type: field.data_type.clone(),
                nullable: field.nullable,
            })
            .collect(),
    };
    catalog_expression_is_jsonb(raw, &schema)
}

pub(crate) fn catalog_expression_is_jsonb(raw: &str, schema: &Schema) -> Result<bool, CassieError> {
    let expression: Expr = serde_json::from_str(&expression_in_sql(raw))
        .map_err(|error| CassieError::Parse(format!("invalid scalar index expression: {error}")))?;
    Ok(
        crate::sql::binder::infer_expr_type(&expression, schema, &HashMap::new(), &[])
            .is_some_and(|kind| kind.flattened() == &DataType::Jsonb),
    )
}

pub(crate) fn evaluate_stored_expression(
    index_name: &str,
    stored_expression: &str,
    row: StoredRow<'_>,
) -> Result<Value, StorageError> {
    evaluate_expression(index_name, stored_expression, row, None, None)
        .map_err(|error| StorageError::EngineCallback(Box::new(error)))
}

pub(crate) fn evaluate_stored_predicate(
    index_name: &str,
    stored_predicate: &str,
    row: StoredRow<'_>,
) -> Result<bool, StorageError> {
    evaluate_predicate(index_name, stored_predicate, row, None, None)
        .map_err(|error| StorageError::EngineCallback(Box::new(error)))
}

fn evaluate_expression(
    index_name: &str,
    raw: &str,
    row: StoredRow<'_>,
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<Value, CassieError> {
    let mut scope = memory
        .map(|memory| memory.scope(mul(raw.len(), 4)?))
        .transpose()?;
    let expression: Expr = serde_json::from_str(raw).map_err(|error| {
        CassieError::Parse(format!(
            "invalid scalar index expression for '{index_name}': {error}"
        ))
    })?;
    if let Some(memory) = memory {
        memory.grow(mul(read_bytes(&expression, row.payload)?, 4)?)?;
    }
    let row = typed_row(&expression, row)?;
    let value = if let Some(memory) = memory {
        filter::evaluate_source_argument_with_memory(
            &row,
            &expression,
            &[],
            &HashMap::new(),
            None,
            controls,
            memory,
        )?
    } else {
        filter::evaluate_expr_value(&row, &expression, &[], None, &HashMap::new(), None, None)?
    };
    if let Some(scope) = scope.as_mut() {
        // The value and its JSON form outlive the evaluation.
        let result_bytes = mul(filter::evaluation::value_workspace_bytes(&value)?, 2)?;
        scope.ensure_admitted(result_bytes)?;
        scope.retain(result_bytes);
    }
    Ok(value)
}

fn evaluate_predicate(
    index_name: &str,
    raw: &str,
    row: StoredRow<'_>,
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<bool, CassieError> {
    let _scope = memory
        .map(|memory| memory.scope(mul(raw.len(), 4)?))
        .transpose()?;
    let predicate: Expr = serde_json::from_str(raw).map_err(|error| {
        CassieError::Parse(format!(
            "invalid scalar index predicate for '{index_name}': {error}"
        ))
    })?;
    if let Some(memory) = memory {
        memory.grow(mul(read_bytes(&predicate, row.payload)?, 4)?)?;
    }
    let row = typed_row(&predicate, row)?;
    let matched = if let Some(memory) = memory {
        match filter::evaluate_source_argument_with_memory(
            &row,
            &predicate,
            &[],
            &HashMap::new(),
            None,
            controls,
            memory,
        )? {
            Value::Bool(value) => value,
            Value::Null => false,
            _ => {
                return Err(CassieError::Execution(
                    "index predicate did not return a boolean".into(),
                ));
            }
        }
    } else {
        !filter::filter_rows(vec![row], &predicate, &[], None, &HashMap::new(), None)?.is_empty()
    };
    Ok(matched)
}

/// The stored bytes of the columns that `expression` reads.
fn read_bytes(expression: &Expr, payload: &serde_json::Value) -> Result<usize, CassieError> {
    fn collect<'a>(expression: &'a Expr, names: &mut BTreeSet<&'a str>) -> Result<(), CassieError> {
        if let Expr::Column(name) = expression {
            names.insert(name);
        }
        expression.try_visit_children(|child| collect(child, names))
    }
    let mut names = BTreeSet::new();
    collect(expression, &mut names)?;
    names
        .into_iter()
        .filter_map(|name| payload.get(name))
        .try_fold(0, |bytes, value| {
            let value_bytes = cassie_runtime::accounted::json::retained_bytes(value)?;
            add(bytes, value_bytes)
        })
}

/// The columns that `expression` reads, with the values and the types that a
/// scan gives a query. A stored expression holds exact column names.
fn typed_row(expression: &Expr, stored: StoredRow<'_>) -> Result<BatchRow, CassieError> {
    let mut values = Vec::new();
    let mut types = Vec::new();
    read_columns(expression, stored, &mut values, &mut types)?;
    Ok(BatchRow::from_projected_values(values).with_optional_data_types(Some(Arc::new(types))))
}

fn read_columns(
    expression: &Expr,
    stored: StoredRow<'_>,
    values: &mut Vec<(ColumnName, Value)>,
    types: &mut Vec<DataType>,
) -> Result<(), CassieError> {
    let Expr::Column(name) = expression else {
        return expression.try_visit_children(|child| read_columns(child, stored, values, types));
    };
    if values.iter().any(|(column, _)| column == name) {
        return Ok(());
    }
    let field = stored
        .schema
        .active_field(name)
        .ok_or_else(|| CassieError::UndefinedColumn(name.clone()))?;
    let data_type =
        FieldMeta::declared(String::new(), field.data_type.clone(), false, None).data_type;
    let value = match stored.payload.get(name) {
        Some(value) => stored_value(name, value, &data_type)?,
        None => Value::Null,
    };
    values.push((name.as_str().into(), value));
    types.push(data_type);
    Ok(())
}

/// A stored value that does not belong to its type is an error. As NULL it
/// would leave its row out of the index.
pub(crate) fn stored_value(
    column: &str,
    stored: &serde_json::Value,
    data_type: &DataType,
) -> Result<Value, CassieError> {
    let value = try_json_to_typed_value(stored, data_type)?;
    if matches!(value, Value::Null) && !stored.is_null() {
        return Err(cassie_runtime::DiagnosticError::new(
            "XX001",
            format!("the stored value of column \"{column}\" does not match its type"),
        )
        .into());
    }
    Ok(value)
}

#[cfg(test)]
#[path = "scalar_expression_tests.rs"]
mod tests;
