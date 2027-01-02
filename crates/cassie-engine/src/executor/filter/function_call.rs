//! Scalar call evaluation preserves argument order and context-owned scratch.
#[cfg(test)]
#[path = "array_constructor_memory_tests.rs"]
mod array_constructor_memory_tests;
#[path = "cardinality_call.rs"]
mod cardinality;
#[cfg(test)]
#[path = "cardinality_memory_tests.rs"]
mod cardinality_memory_tests;
#[cfg(test)]
#[path = "json_object_keys_argument_tests.rs"]
mod json_object_keys_argument_tests;

use super::{
    array_functions, datum_size, evaluate_builtin_function, evaluate_coalesce,
    evaluate_user_defined_function, json_builders, text_selection, EvalContext, FunctionCall,
    QueryError, RowAccess, Value,
};
use crate::executor::filter::EvaluationMemory;

#[cfg(test)]
thread_local! {
    static INPUT_VALUE_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(in crate::executor::filter) fn record_input_value_clone(present: bool) {
    if present {
        INPUT_VALUE_CLONES.with(|count| count.set(count.get().saturating_add(1)));
        cardinality_memory_tests::observe_leaf_copy();
    }
}
#[cfg(test)]
fn take_input_value_clone_count() -> usize {
    INPUT_VALUE_CLONES.with(|count| count.replace(0))
}

/// Evaluates a call. Its result stays charged until the enclosing call or the
/// whole expression ends; its arguments are given back when it returns.
pub(in crate::executor::filter) fn evaluate_function<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
) -> Result<Value, QueryError> {
    let Some(results) = context.results.filter(|_| context.memory.is_none()) else {
        return evaluate_call(function, row, context);
    };
    let held = results.bytes();
    let charged_before = context.deletion_memory.map_or(0, EvaluationMemory::bytes);
    let value = evaluate_call(function, row, context)?;
    results.shrink_to(held);
    // The owner of controlled JSON work already holds a JSON result.
    let bytes = match (&value, context.deletion_memory) {
        (Value::Json(_), Some(_)) => 0,
        (_, None) => cassie_runtime::memory::retained::value_clone_bytes(&value)?,
        (_, Some(owner)) => cassie_runtime::memory::retained::value_clone_bytes(&value)?
            .saturating_sub(owner.bytes().saturating_sub(charged_before)),
    };
    if bytes > 0 {
        results.grow(bytes)?;
    }
    Ok(value)
}

fn evaluate_call<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
) -> Result<Value, QueryError> {
    let routine_memory_baseline = context.memory.map(EvaluationMemory::bytes);
    let name = function.name.to_ascii_lowercase();
    let local_name = name.rsplit('.').next().unwrap_or(&name);
    let argument_context = if context.memory.is_none()
        && matches!(
            local_name,
            "power" | "pow" | "to_char" | "to_date" | "to_timestamp"
        ) {
        EvalContext {
            memory: context.deletion_memory,
            ..context
        }
    } else {
        context
    };
    let mut argument_memory_scope = if matches!(
        local_name,
        "power" | "pow" | "to_char" | "to_date" | "to_timestamp"
    ) {
        argument_context
            .memory
            .map(|memory| memory.scope(0))
            .transpose()?
    } else {
        None
    };
    if let Some(result) = evaluate_early_function(&name, function, row, context) {
        return result;
    }

    let mut args = evaluate_argument_values(function, row, argument_context, &name)?;

    if name == "width_bucket"
        && context
            .user_functions
            .get(&name)
            .is_some_and(|metadata| metadata.args.len() == function.args.len())
    {
        return evaluate_user_defined_function(&name, row, context, args, routine_memory_baseline);
    }

    if name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION {
        reserve_array_workspace(context, &args)?;
        return evaluate_array_constructor(function, row, args);
    }
    super::super::text_output::render_arguments(local_name, function, row, context, &mut args);
    reserve_argument_workspace(context, &args)?;
    if name == crate::sql::ast::ROW_CONSTRUCTOR_FUNCTION {
        return Ok(evaluate_row_constructor(args));
    }
    if name == crate::sql::ast::NAMED_ROW_FUNCTION {
        return Ok(evaluate_named_row(function, args, row));
    }
    if name == crate::sql::ast::FIELD_ACCESS_FUNCTION {
        return evaluate_field_access(function, args);
    }
    reject_record_arguments(local_name, &args)?;

    if let Some(result) = json_builders::evaluate(function, row, &args, context) {
        return result;
    }
    #[cfg(test)]
    if matches!(name.as_str(), "cardinality" | "pg_catalog.cardinality") {
        cardinality_memory_tests::observe_native_dispatch(context, &args);
    }
    if let Some(result) = array_functions::evaluate(
        name.strip_prefix("pg_catalog.").unwrap_or(&name),
        &args,
        context,
    ) {
        return result;
    }

    let result =
        evaluate_builtin_function(&name, function, row, &args, context).unwrap_or_else(|| {
            evaluate_user_defined_function(&name, row, context, args, routine_memory_baseline)
        })?;
    let retained_bytes = retained_result_bytes(&result, local_name);
    if retained_bytes > 0 {
        if let Some(scope) = argument_memory_scope.as_mut() {
            scope.retain_existing(retained_bytes)?;
        }
    }
    Ok(result)
}

fn evaluate_early_function<R: RowAccess + ?Sized>(
    name: &str,
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
) -> Option<Result<Value, QueryError>> {
    if name == crate::sql::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION {
        let [array] = function.args.as_slice() else {
            return Some(Err(cassie_runtime::CassieError::Execution(
                "invalid internal VARIADIC array argument".into(),
            )
            .into()));
        };
        return Some(super::super::evaluate_expr_value_with_context(
            row, array, context,
        ));
    }
    if crate::sql::functions::is_column_size(name) {
        return Some(datum_size::evaluate(function, row, context));
    }
    if name == "coalesce" {
        return Some(evaluate_coalesce(function, row, context));
    }
    if let Some(result) = super::regex_functions::evaluate_expression(function, row, context) {
        return Some(result);
    }
    if let Some(result) = super::enum_functions::evaluate_expression(function, row, context) {
        return Some(result);
    }
    if let Some(result) = super::graph_functions::evaluate_expression(function, row, context) {
        return Some(result);
    }
    if let Some(result) = borrowed_object_keys_argument(name, function, row, context) {
        return Some(result);
    }
    matches!(name, "cardinality" | "pg_catalog.cardinality")
        .then(|| cardinality::evaluate(function, row, context))
}

fn retained_result_bytes(result: &Value, local_name: &str) -> usize {
    match (result, local_name) {
        (Value::String(text), "to_char") => text.capacity(),
        (Value::Typed(value @ crate::types::typed::TypedValue::Numeric(_)), "power" | "pow") => {
            value.heap_bytes()
        }
        _ => 0,
    }
}

fn reserve_argument_workspace(context: EvalContext<'_>, args: &[Value]) -> Result<(), QueryError> {
    let Some(memory) = context.memory else {
        return Ok(());
    };
    let bytes = args.iter().try_fold(1024, |bytes, value| {
        cassie_runtime::memory::retained::add(
            bytes,
            cassie_runtime::memory::retained::mul(
                super::super::cast_admission::value_workspace_bytes(value)?,
                8,
            )?,
        )
    })?;
    memory.grow(bytes)?;
    Ok(())
}

/// ARRAY moves native values. Only flattening directories and dimensions need
/// new backing; existing argument owners retain the moved element payloads.
fn reserve_array_workspace(context: EvalContext<'_>, args: &[Value]) -> Result<(), QueryError> {
    use cassie_runtime::memory::retained::{add, grown_capacity, mul};
    use std::mem::size_of;

    let Some(memory) = context.memory else {
        return Ok(());
    };
    let mut rank = 0;
    let mut elements = 0;
    for value in args {
        if let Value::Array(array) = value {
            rank = rank.max(array.dimensions().len());
            elements = add(elements, array.len())?;
        }
    }
    let bytes = if rank == 0 {
        // The scalar constructor reuses the already-admitted argument Vec.
        size_of::<crate::types::ArrayDimension>()
    } else {
        // A replacement flattened Vec can overlap its old buffer. Dimensions
        // similarly grow, with both retained and current child copies present.
        add(
            // Chunked extend can start from a non-power-of-two capacity. Old
            // plus replacement backing stays below three times the final length.
            mul(mul(elements.max(4), 3)?, size_of::<Value>())?,
            mul(
                add(mul(grown_capacity(add(rank, 1)?, 4)?, 2)?, mul(rank, 2)?)?,
                size_of::<crate::types::ArrayDimension>(),
            )?,
        )?
    };
    memory.grow(bytes)
}

fn evaluate_argument_values<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
    name: &str,
) -> Result<Vec<Value>, QueryError> {
    #[cfg(test)]
    if name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION {
        let bytes = context
            .memory
            .map_or(0, super::super::evaluation::EvaluationMemory::bytes);
        crate::executor::execution::graph_memory_test_observer::record(
            "before_array_arguments",
            bytes,
        );
    }
    if name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION {
        if let Some(memory) = context.memory {
            memory.grow(cassie_runtime::memory::retained::mul(
                cassie_runtime::memory::retained::grown_capacity(function.args.len(), 4)?,
                std::mem::size_of::<Value>(),
            )?)?;
        }
    }
    #[cfg(test)]
    if name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION {
        let bytes = context
            .memory
            .map_or(0, super::super::evaluation::EvaluationMemory::bytes);
        crate::executor::execution::graph_memory_test_observer::record(
            "copy_array_arguments",
            bytes,
        );
    }
    #[cfg(test)]
    if matches!(name, "cardinality" | "pg_catalog.cardinality") {
        cardinality_memory_tests::observe_argument_directory(context);
    }
    let mut evaluated = Vec::new();
    for (index, argument) in function.args.iter().enumerate() {
        if matches!(argument, super::Expr::StringLiteral(_)) {
            super::super::evaluation::admit_leaf(row, argument, context)?;
        }
        let value =
            text_selection::literal_argument(name, index, argument, &function.args, context.params)
                .or_else(|| {
                    super::super::conditional::evaluate_argument(name, argument, row, context)
                })
                .unwrap_or_else(|| {
                    super::super::evaluate_expr_value_with_context(row, argument, context)
                })?;
        let value = if name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION {
            super::super::document_elements::of_constructor(argument, value)
        } else {
            value
        };
        if let Some(memory) = context.memory {
            memory.grow(cassie_runtime::memory::retained::mul(
                super::super::cast_admission::value_workspace_bytes(&value)?,
                4,
            )?)?;
        }
        if crate::sql::functions::json::is_variadic_array_argument(argument) {
            // A path is one array, including an empty or SQL-null array.
            // Expanding it here would lose that distinction before extraction.
            if crate::sql::functions::function(name).is_some_and(|function| {
                matches!(
                    function.id,
                    crate::sql::functions::FunctionId::Json(
                        crate::sql::functions::json::JsonFunction::ExtractPath { .. }
                    )
                )
            }) {
                evaluated.push(value);
                continue;
            }
            let Value::Array(array) = value else {
                return Err(QueryError::General(
                    "VARIADIC arguments require an array".into(),
                ));
            };
            evaluated.extend(array.elements().iter().cloned());
        } else {
            evaluated.push(value);
        }
    }
    Ok(evaluated)
}

/// Built-ins that accept a record argument; every other function over a
/// record is undefined, as in PostgreSQL (`function abs(record) does not exist`).
const RECORD_TOLERANT_FUNCTIONS: &[&str] = &[
    "pg_typeof",
    "nullif",
    "greatest",
    "least",
    "num_nulls",
    "num_nonnulls",
    "to_json",
    "to_jsonb",
    "row_to_json",
    "concat",
    "concat_ws",
    "format",
    "quote_nullable",
    "quote_literal",
    "json_build_object",
    "jsonb_build_object",
    "json_build_array",
    "jsonb_build_array",
];

fn reject_record_arguments(name: &str, args: &[Value]) -> Result<(), QueryError> {
    let is_record =
        |value: &Value| matches!(value, Value::Typed(typed) if typed.as_record().is_some());
    if !args.iter().any(is_record) || RECORD_TOLERANT_FUNCTIONS.contains(&name) {
        return Ok(());
    }
    let types = args
        .iter()
        .map(|value| match value {
            Value::Typed(typed) => typed.as_record().map_or_else(
                || crate::types::composite::value_data_type(value).type_name(),
                |record| record.descriptor().name.clone(),
            ),
            other => crate::types::composite::value_data_type(other).type_name(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(cassie_runtime::CassieError::from(
        cassie_runtime::DiagnosticError::new(
            "42883",
            format!("function {name}({types}) does not exist"),
        )
        .with_hint(
            "No function matches the given name and argument types. You might need to add explicit type casts.",
        ),
    )
    .into())
}

/// `ROW(a, b, ...)`: an anonymous record whose field types follow the values.
fn evaluate_row_constructor(args: Vec<Value>) -> Value {
    let fields = args
        .into_iter()
        .map(|value| {
            let data_type = crate::types::composite::value_data_type(&value);
            (value, data_type)
        })
        .collect();
    Value::Typed(crate::types::typed::TypedValue::Record(
        crate::types::RecordValue::anonymous(fields),
    ))
}

/// The row of a relation, whose arguments are the name and value of each column.
fn evaluate_named_row<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    args: Vec<Value>,
    row: &R,
) -> Value {
    let columns = function.args.as_chunks::<2>().0;
    let (values, fields) = args
        .into_iter()
        .skip(1)
        .step_by(2)
        .zip(columns)
        .map(|(value, [name, expression])| {
            // A JSON document and ordinary text have the same string
            // carrier. Retain the declared type of the source column.
            let document = match expression {
                super::Expr::Column(column) => row.column_type(column),
                _ => None,
            }
            .filter(|kind| kind.is_json());
            let field = crate::types::composite::CompositeField {
                name: match name {
                    super::Expr::StringLiteral(name) => name.clone(),
                    _ => String::new(),
                },
                data_type: document
                    .cloned()
                    .unwrap_or_else(|| crate::types::composite::value_data_type(&value)),
            };
            (value, field)
        })
        .unzip();
    Value::Typed(crate::types::typed::TypedValue::Record(
        crate::types::RecordValue::of_columns(values, fields),
    ))
}

/// `(record).field`: NULL for a NULL record, the named field otherwise.
fn evaluate_field_access(function: &FunctionCall, args: Vec<Value>) -> Result<Value, QueryError> {
    let Some(super::Expr::StringLiteral(field)) = function.args.get(1) else {
        return Err(QueryError::General(
            "field selection requires a field name".into(),
        ));
    };
    if field == crate::sql::ast::FIELD_ACCESS_ALL {
        return Err(cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
            "0A000",
            "(expression).* expansion is supported only for a column or cast in the SELECT list"
                .to_string(),
        ))
        .into());
    }
    match args.into_iter().next() {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::Typed(crate::types::typed::TypedValue::Record(record))) => {
            record.field(field).cloned().ok_or_else(|| {
                cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
                    "42703",
                    format!(
                        "column \"{field}\" not found in data type {}",
                        record.descriptor().name
                    ),
                ))
                .into()
            })
        }
        Some(_) => Err(
            cassie_runtime::CassieError::from(cassie_runtime::DiagnosticError::new(
                "42809",
                format!("column notation .{field} applied to a non-composite value"),
            ))
            .into(),
        ),
    }
}

fn evaluate_array_constructor<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    args: Vec<Value>,
) -> Result<Value, QueryError> {
    let nested = args.iter().any(|value| matches!(value, Value::Array(_)))
        || function.args.iter().any(|argument| match argument {
            super::Expr::Cast {
                data_type: super::DataType::Array(_),
                ..
            } => true,
            super::Expr::Column(name) => {
                matches!(row.column_type(name), Some(super::DataType::Array(_)))
            }
            _ => false,
        });
    crate::types::SqlArray::from_constructor_values(args, nested)
        .map(Value::Array)
        .map_err(|message| {
            if message == "number of array dimensions exceeds the maximum allowed (6)" {
                return cassie_runtime::CassieError::ResourceLimit(message).into();
            }
            QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "2202E",
                    "multidimensional arrays must have array expressions with matching dimensions"
                        .to_string(),
                )
                .into(),
            )
        })
}

fn borrowed_object_keys_argument<R: RowAccess + ?Sized>(
    name: &str,
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
) -> Option<Result<Value, QueryError>> {
    if !matches!(name, "json_object_keys" | "jsonb_object_keys") || context.memory.is_some() {
        return None;
    }
    let [argument @ (super::Expr::Column(_) | super::Expr::Param(_))] = function.args.as_slice()
    else {
        return None;
    };
    let owner = context.deletion_memory?;
    let controls = context.controls.or_else(|| {
        context
            .session
            .and_then(super::CassieSession::statement_execution_controls)
    })?;
    Some((|| {
        let argument_scratch = context
            .session
            .map(|session| session.statement_text_scratch(argument))
            .transpose()?;
        super::super::evaluation::admit_leaf(row, argument, context)?;
        let null = Value::Null;
        let value = match argument {
            super::Expr::Column(name) => {
                super::super::column_value_ref(row, name, context.local_args)
            }
            super::Expr::Param(index) => context.params.get(*index),
            _ => unreachable!("direct argument selected above"),
        }
        .unwrap_or(&null);
        drop(argument_scratch);
        super::json_functions::evaluate_with_owner(
            name,
            std::slice::from_ref(value),
            Some(controls),
            Some(owner),
        )
        .expect("selected JSON object-key builtin")
    })())
}
