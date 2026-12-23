//! Engine evaluation of the expressions stored by scalar indexes.

use std::collections::HashMap;

use cassie_storage::row_blob::RowSchema;
use cassie_storage::{ScalarExpressionEvaluationError, ScalarExpressionEvaluator, StorageError};

use crate::catalog::IndexMeta;
use crate::executor::filter;
use crate::sql::ast::Expr;
use crate::types::{ColumnName, DataType, FieldSchema, Schema, Value};
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

struct EngineScalarExpressionEvaluator<'a> {
    index_name: &'a str,
}

impl ScalarExpressionEvaluator for EngineScalarExpressionEvaluator<'_> {
    type Error = CassieError;

    fn is_jsonb(&self, expression: &str, schema: &RowSchema) -> Result<bool, CassieError> {
        expression_is_jsonb(expression, schema)
    }

    fn evaluate(
        &self,
        stored_expression: &str,
        row: &[(ColumnName, Value)],
    ) -> Result<Value, CassieError> {
        evaluate_expression(self.index_name, stored_expression, row)
    }
}

pub(crate) fn key_values(
    index: &IndexMeta,
    payload: &serde_json::Value,
    row_schema: &RowSchema,
) -> Result<Option<Vec<serde_json::Value>>, CassieError> {
    let evaluator = EngineScalarExpressionEvaluator {
        index_name: &index.name,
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
) -> Result<bool, CassieError> {
    Midge::payload_matches_scalar_index_predicate(index, payload, row_schema, evaluate_predicate)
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
    let expression: Expr = serde_json::from_str(raw)
        .map_err(|error| CassieError::Parse(format!("invalid scalar index expression: {error}")))?;
    Ok(
        crate::sql::binder::infer_expr_type(&expression, schema, &HashMap::new(), &[])
            .is_some_and(|kind| kind.flattened() == &DataType::Jsonb),
    )
}

pub(crate) fn evaluate_stored_expression(
    index_name: &str,
    stored_expression: &str,
    row: &[(ColumnName, Value)],
) -> Result<Value, StorageError> {
    evaluate_expression(index_name, stored_expression, row)
        .map_err(|error| StorageError::EngineCallback(Box::new(error)))
}

pub(crate) fn evaluate_stored_predicate(
    index_name: &str,
    stored_predicate: &str,
    row: Vec<(ColumnName, Value)>,
) -> Result<bool, StorageError> {
    evaluate_predicate(index_name, stored_predicate, row)
        .map_err(|error| StorageError::EngineCallback(Box::new(error)))
}

fn evaluate_expression(
    index_name: &str,
    raw: &str,
    row: &[(ColumnName, Value)],
) -> Result<Value, CassieError> {
    let expression: Expr = serde_json::from_str(raw).map_err(|error| {
        CassieError::Parse(format!(
            "invalid scalar index expression for '{index_name}': {error}"
        ))
    })?;
    filter::evaluate_expr_value(row, &expression, &[], None, &HashMap::new(), None, None)
        .map_err(CassieError::from)
}

fn evaluate_predicate(
    index_name: &str,
    raw: &str,
    row: Vec<(ColumnName, Value)>,
) -> Result<bool, CassieError> {
    let predicate: Expr = serde_json::from_str(raw).map_err(|error| {
        CassieError::Parse(format!(
            "invalid scalar index predicate for '{index_name}': {error}"
        ))
    })?;
    let matched = !filter::filter_rows(vec![row], &predicate, &[], None, &HashMap::new(), None)
        .map_err(CassieError::from)?
        .is_empty();
    Ok(matched)
}
