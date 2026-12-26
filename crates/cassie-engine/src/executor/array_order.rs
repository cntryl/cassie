//! Declared ARRAY ordering without changing JSON values or storage encoding.
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::ControlFlow;

use crate::catalog::FunctionMeta;
use crate::sql::ast::Expr;
use crate::types::{ColumnName, DataType, Schema, SqlArray, Value};

use super::batch::RowAccess;
use super::semantic::SemanticValue;

pub(super) mod sort_bit;
pub(super) mod sort_numeric;
pub(super) mod sort_vector;

pub(super) fn expression_type<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    functions: &HashMap<String, FunctionMeta>,
) -> Option<DataType> {
    expression_type_with_parameter_oids(row, expr, functions, &[])
}

pub(super) fn expression_type_with_parameter_oids<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    functions: &HashMap<String, FunctionMeta>,
    parameter_type_oids: &[i32],
) -> Option<DataType> {
    if let Expr::Column(name) = expr {
        return row.column_type(name).cloned();
    }
    let mut columns = Vec::new();
    collect_columns(row, expr, &mut columns);
    crate::sql::binder::infer_expr_type(
        expr,
        &Schema::from_iter(columns),
        functions,
        parameter_type_oids,
    )
}

fn collect_columns<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    columns: &mut Vec<(String, DataType)>,
) {
    if let Expr::Column(name) = expr {
        if let Some(data_type) = row.column_type(name) {
            columns.push((name.clone(), data_type.clone()));
        }
    }
    let _: ControlFlow<()> = expr.try_for_each_child(|child| {
        collect_columns(row, child, columns);
        ControlFlow::Continue(())
    });
}

pub(super) fn key<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<SemanticValue, cassie_runtime::CassieError> {
    key_with_parameter_oids(row, expr, value, functions, &[], controls)
}

pub(super) fn key_with_parameter_oids<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    parameter_type_oids: &[i32],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<SemanticValue, cassie_runtime::CassieError> {
    if let Some(key) = super::search_lineage::extract(row, expr, controls)? {
        return Ok(key);
    }
    key_after_lineage(row, expr, value, functions, parameter_type_oids, controls)
}

fn key_after_lineage<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    parameter_type_oids: &[i32],
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<SemanticValue, cassie_runtime::CassieError> {
    let declared = match expr {
        Expr::Column(name) => row.column_type(name),
        Expr::Cast { data_type, .. } => Some(data_type),
        _ => None,
    };
    if let Some(declared) = declared {
        if matches!(declared, DataType::Char { .. }) || super::semantic::jsonb_type(declared) {
            return super::semantic::typed_value(value, Some(declared), controls);
        }
        if let (DataType::Json, Value::Json(serde_json::Value::Number(number))) = (declared, value)
        {
            // `1` and `1.0` are one number, though each keeps its text.
            if let Some(number) = plain_number(number) {
                return super::semantic::typed_value(&number, None, controls);
            }
        }
        return typed_key(value, Some(declared), controls);
    }
    if matches!(expr, Expr::Column(_)) {
        return super::semantic::typed_value(value, None, controls);
    }
    let inferred = expression_type_with_parameter_oids(row, expr, functions, parameter_type_oids);
    if inferred.as_ref().is_some_and(super::semantic::jsonb_type) {
        return super::semantic::typed_value(value, inferred.as_ref(), controls);
    }
    typed_key(value, inferred.as_ref(), controls)
}

/// The value of a JSON number that an integer or a float holds exactly.
fn plain_number(number: &serde_json::Number) -> Option<Value> {
    if let Some(integer) = number.as_i64() {
        return Some(Value::Int64(integer));
    }
    let float = number.as_f64().filter(|float| float.is_finite())?;
    (float.to_string() == number.to_string() || format!("{float:.1}") == number.to_string())
        .then_some(Value::Float64(float))
}

pub(super) fn sort_vector_key<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    expected: &DataType,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(SemanticValue, Option<usize>), cassie_runtime::CassieError> {
    if let Some(key) = super::search_lineage::extract(row, expr, Some(controls))? {
        return Ok((key, None));
    }
    let matches = match expr {
        Expr::Column(name) => row.column_type(name) == Some(expected),
        Expr::Cast { data_type, .. } => data_type == expected,
        _ => expression_type(row, expr, functions).as_ref() == Some(expected),
    };
    if matches {
        let (key, retained) = sort_vector::build(value, controls)?;
        return Ok((key, Some(retained)));
    }
    key_after_lineage(row, expr, value, functions, &[], Some(controls)).map(|key| (key, None))
}

pub(super) fn sort_numeric_key<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    expected: &DataType,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(SemanticValue, Option<usize>), cassie_runtime::CassieError> {
    if let Some(key) = super::search_lineage::extract(row, expr, Some(controls))? {
        return Ok((key, None));
    }
    let matches = match expr {
        Expr::Column(name) => row.column_type(name) == Some(expected),
        Expr::Cast { data_type, .. } => data_type == expected,
        _ => expression_type(row, expr, functions).as_ref() == Some(expected),
    };
    if matches {
        let (key, retained) = sort_numeric::build(value, controls)?;
        return Ok((key, Some(retained)));
    }
    key_after_lineage(row, expr, value, functions, &[], Some(controls)).map(|key| (key, None))
}

pub(super) fn sort_bit_key<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    value: &Value,
    functions: &HashMap<String, FunctionMeta>,
    expected: &DataType,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(SemanticValue, Option<usize>), cassie_runtime::CassieError> {
    if let Some(key) = super::search_lineage::extract(row, expr, Some(controls))? {
        return Ok((key, None));
    }
    let matches = match expr {
        Expr::Column(name) => row.column_type(name) == Some(expected),
        Expr::Cast { data_type, .. } => data_type == expected,
        _ => expression_type(row, expr, functions).as_ref() == Some(expected),
    };
    if matches {
        let (key, retained) = sort_bit::build(value, controls)?;
        return Ok((key, Some(retained)));
    }
    key_after_lineage(row, expr, value, functions, &[], Some(controls)).map(|key| (key, None))
}

fn typed_key(
    value: &Value,
    data_type: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<SemanticValue, cassie_runtime::CassieError> {
    let Some(DataType::Array(element_type)) = data_type else {
        return super::semantic::typed_value(value, None, controls);
    };
    match value {
        Value::Array(array) if matches!(element_type.as_ref(), DataType::Vector(_)) => {
            Ok(SemanticValue::SqlArray {
                dimensions: array
                    .dimensions()
                    .iter()
                    .map(|dimension| (dimension.length, dimension.lower_bound))
                    .collect(),
                elements: array
                    .elements()
                    .iter()
                    .map(|element| match element {
                        Value::Vector(vector) => SemanticValue::Array(
                            vector
                                .values
                                .iter()
                                .map(|value| {
                                    SemanticValue::from_value(&Value::Float64(f64::from(*value)))
                                })
                                .collect(),
                        ),
                        value => SemanticValue::from_value(value),
                    })
                    .collect(),
            })
        }
        // The text of a date sorts by its year only within four digits.
        Value::Array(array)
            if crate::types::stored_text::stored_time_type(element_type).is_some() =>
        {
            let kind = crate::types::stored_text::stored_time_type(element_type);
            let read = |element: &Value| match kind {
                Some(kind) => super::filter::temporal::arrays::read(element.clone(), kind),
                None => element.clone(),
            };
            Ok(SemanticValue::SqlArray {
                dimensions: array
                    .dimensions()
                    .iter()
                    .map(|dimension| (dimension.length, dimension.lower_bound))
                    .collect(),
                elements: array
                    .elements()
                    .iter()
                    .map(|element| SemanticValue::from_value(&read(element)))
                    .collect(),
            })
        }
        Value::Json(json) => {
            Ok(array_key(json, element_type).unwrap_or_else(|| SemanticValue::from_value(value)))
        }
        Value::String(text) => Ok(crate::types::array::parse_json_document(text)
            .ok()
            .and_then(|json| array_key(&json, element_type))
            .unwrap_or_else(|| SemanticValue::from_value(value))),
        _ => super::semantic::typed_value(value, None, controls),
    }
}

fn array_key(json: &serde_json::Value, element_type: &DataType) -> Option<SemanticValue> {
    Some(SemanticValue::Array(
        json.as_array()?
            .iter()
            .map(|value| element_key(value, element_type))
            .collect(),
    ))
}

fn element_key(value: &serde_json::Value, data_type: &DataType) -> SemanticValue {
    if matches!(data_type, DataType::Json | DataType::Jsonb) && !value.is_null() {
        return SemanticValue::from_value(&Value::Json(value.clone()));
    }
    match value {
        serde_json::Value::Null => SemanticValue::Null,
        serde_json::Value::Bool(value) => SemanticValue::from_value(&Value::Bool(*value)),
        serde_json::Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                SemanticValue::from_value(&Value::Int64(value))
            } else if let Some(value) = number.as_f64() {
                SemanticValue::from_value(&Value::Float64(value))
            } else {
                SemanticValue::from_value(&Value::Json(value.clone()))
            }
        }
        serde_json::Value::String(text) => {
            let canonical =
                match data_type {
                    DataType::Char { .. } => {
                        crate::types::char_text::canonical_char_text(text).to_owned()
                    }
                    DataType::Date => crate::types::temporal::canonical_date(text)
                        .unwrap_or_else(|_| text.clone()),
                    DataType::Time => crate::types::temporal::canonical_time(text)
                        .unwrap_or_else(|_| text.clone()),
                    DataType::Timestamp => crate::types::temporal::canonical_timestamp(text)
                        .unwrap_or_else(|_| text.clone()),
                    DataType::Uuid => uuid::Uuid::parse_str(text)
                        .map_or_else(|_| text.clone(), |value| value.to_string()),
                    DataType::Bytea => crate::midge::row_blob::canonical_bytea_text(text)
                        .unwrap_or_else(|_| text.clone()),
                    _ => text.clone(),
                };
            SemanticValue::from_value(&Value::String(canonical))
        }
        serde_json::Value::Array(values) if matches!(data_type, DataType::Vector(_)) => {
            SemanticValue::Array(
                values
                    .iter()
                    .map(|value| element_key(value, &DataType::Float))
                    .collect(),
            )
        }
        _ => SemanticValue::from_value(&Value::Json(value.clone())),
    }
}

/// EXCLUDED values are local arguments from the same target schema as the
/// existing conflict row. Resolve their declared type without copying their
/// values into that row or changing normal value lookup.
struct ComparisonScope<'a, R: ?Sized> {
    row: &'a R,
    local_args: Option<&'a HashMap<String, Value>>,
}

impl<R: RowAccess + ?Sized> RowAccess for ComparisonScope<'_, R> {
    fn get(&self, name: &str) -> Option<&Value> {
        self.row.get(name)
    }
    fn entries(&self) -> &[(ColumnName, Value)] {
        self.row.entries()
    }
    fn has_array_types(&self) -> bool {
        self.row.has_array_types()
    }
    fn column_type(&self, name: &str) -> Option<&DataType> {
        self.row.column_type(name).or_else(|| {
            let key = crate::sql::ColumnIdentifierPath::parse(name)
                .map_or_else(|_| name.to_ascii_lowercase(), |column| column.lookup_key());
            let local_args = self.local_args?;
            if !local_args.contains_key(&key) {
                return None;
            }
            self.row.column_type(key.strip_prefix("excluded.")?)
        })
    }
}

/// Only untyped parameters inherit an ARRAY peer's element type. A declared
/// JSON column never becomes an ARRAY merely because its peer is one.
pub(super) fn compare<R: RowAccess + ?Sized>(
    row: &R,
    left: (&Expr, &Value),
    right: (&Expr, &Value),
    functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
) -> Option<Ordering> {
    let (left_type, right_type) = comparison_types(row, left, right, functions, local_args)?;
    let left = array_value(left.1, &left_type)?;
    let right = array_value(right.1, &right_type)?;
    compare_elements(&left, &right, &left_type, &right_type)
}

fn compare_elements(
    left: &SqlArray,
    right: &SqlArray,
    left_type: &DataType,
    right_type: &DataType,
) -> Option<Ordering> {
    use crate::types::stored_text::stored_time_type;
    let kind =
        stored_time_type(left_type).filter(|kind| stored_time_type(right_type) == Some(*kind));
    super::filter::array_operators::compare_with_kind(left, right, kind)
}

pub(super) fn compare_with_controls<R: RowAccess + ?Sized>(
    row: &R,
    left: (&Expr, &Value),
    right: (&Expr, &Value),
    functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<Ordering>, cassie_runtime::CassieError> {
    let (Some(controls), Value::Array(left_array), Value::Array(right_array)) =
        (controls, left.1, right.1)
    else {
        return Ok(compare(row, left, right, functions, local_args));
    };
    let Some((left_type, right_type)) = comparison_types(row, left, right, functions, local_args)
    else {
        return Ok(None);
    };
    if matches!(
        (&left_type, &right_type),
        (DataType::Jsonb, DataType::Jsonb) | (DataType::Composite(_), DataType::Composite(_))
    ) {
        return crate::executor::filter::compare_sql_arrays_controlled(
            left_array,
            right_array,
            controls,
        );
    }
    Ok(compare_elements(
        left_array,
        right_array,
        &left_type,
        &right_type,
    ))
}

pub(super) enum DirectArrayComparison {
    NotApplicable,
    Unordered,
    Ordered(Ordering),
}

pub(super) fn compare_direct_arrays<R: RowAccess + ?Sized>(
    row: &R,
    left: (&Expr, &crate::types::SqlArray),
    right: (&Expr, &crate::types::SqlArray),
    functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<DirectArrayComparison, cassie_runtime::CassieError> {
    if !has_record_element(left.1, controls)? && !has_record_element(right.1, controls)? {
        if !row.has_array_types() {
            return Ok(DirectArrayComparison::NotApplicable);
        }
        let is_jsonb_column = |expr: &Expr| match expr {
            Expr::Column(name) => {
                matches!(row.column_type(name), Some(DataType::Array(element)) if matches!(element.as_ref(), DataType::Jsonb))
            }
            _ => false,
        };
        let left_column = is_jsonb_column(left.0);
        let right_column = is_jsonb_column(right.0);
        if !((left_column && (right_column || matches!(right.0, Expr::Param(_))))
            || (right_column && matches!(left.0, Expr::Param(_))))
        {
            return Ok(DirectArrayComparison::NotApplicable);
        }
        if !matches!(
            comparison_expression_types(row, left.0, right.0, functions, local_args),
            Some((DataType::Jsonb, DataType::Jsonb))
        ) {
            return Ok(DirectArrayComparison::NotApplicable);
        }
    }
    Ok(
        match crate::executor::filter::compare_sql_arrays_controlled(left.1, right.1, controls)? {
            Some(ordering) => DirectArrayComparison::Ordered(ordering),
            None => DirectArrayComparison::Unordered,
        },
    )
}

fn has_record_element(
    array: &SqlArray,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<bool, cassie_runtime::CassieError> {
    for value in array.elements() {
        controls.check_interruption()?;
        if !value.is_null() {
            return Ok(matches!(
                value,
                Value::Typed(crate::types::typed::TypedValue::Record(_))
            ));
        }
    }
    Ok(false)
}

fn comparison_types<R: RowAccess + ?Sized>(
    row: &R,
    left: (&Expr, &Value),
    right: (&Expr, &Value),
    functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
) -> Option<(DataType, DataType)> {
    if !row.has_array_types() || matches!(left.1, Value::Null) || matches!(right.1, Value::Null) {
        return None;
    }
    comparison_expression_types(row, left.0, right.0, functions, local_args)
}

fn comparison_expression_types<R: RowAccess + ?Sized>(
    row: &R,
    left: &Expr,
    right: &Expr,
    functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
) -> Option<(DataType, DataType)> {
    let scope = ComparisonScope { row, local_args };
    let mut left_type = expression_type(&scope, left, functions);
    let mut right_type = expression_type(&scope, right, functions);
    if matches!(left_type, Some(DataType::Array(_))) && parameter_context(right) {
        right_type.clone_from(&left_type);
    }
    if matches!(right_type, Some(DataType::Array(_))) && parameter_context(left) {
        left_type.clone_from(&right_type);
    }
    let (Some(DataType::Array(left_type)), Some(DataType::Array(right_type))) =
        (left_type, right_type)
    else {
        return None;
    };
    Some((*left_type, *right_type))
}

fn array_value(value: &Value, element_type: &DataType) -> Option<crate::types::SqlArray> {
    match value {
        Value::Array(array) => Some(array.clone()),
        Value::Json(value) => {
            crate::types::SqlArray::from_nested_json_typed(value, element_type).ok()
        }
        Value::String(text) => crate::types::array::parse_json_document(text)
            .ok()
            .and_then(|value| {
                crate::types::SqlArray::from_nested_json_typed(&value, element_type).ok()
            })
            .or_else(|| {
                let value = crate::types::array::parse_text_array(text, element_type).ok()?;
                crate::types::SqlArray::from_nested_json_typed(&value, element_type).ok()
            }),
        _ => None,
    }
}

fn parameter_context(expr: &Expr) -> bool {
    match expr {
        Expr::Param(_) | Expr::Null => true,
        Expr::Function(function) if function.name.eq_ignore_ascii_case("coalesce") => {
            function.expressions().all(parameter_context)
        }
        Expr::Case {
            branches,
            else_expr,
            ..
        } => {
            branches.iter().all(|(_, value)| parameter_context(value))
                && else_expr.as_deref().is_none_or(parameter_context)
        }
        _ => false,
    }
}
