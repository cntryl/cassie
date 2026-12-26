//! Canonicalizes bound string parameters by their inferred SQL type.
//!
//! Inline `UUID`, `BYTEA`, `DATE`, `TIME` and `TIMESTAMP` literals are
//! canonicalized against their column type by the binder and on write. A
//! bound `Value::String` parameter must match the same rows, so each one
//! whose type the statement implies is rewritten to the same canonical text.

use super::{Cassie, CassieSession};
use crate::catalog::Catalog;
use crate::sql::ast::{ParsedStatement, QueryStatement, SessionObjectStatement};
use crate::types::{DataType, Value};
use cassie_runtime::CassieError;

#[path = "query_parameters/admission.rs"]
mod admission;
pub(super) use admission::{admit_parameter_types, prepare_bound_parameters};

/// Returns the type of each parameter that was rewritten.
pub(super) fn canonicalize_string_parameters(
    parsed: &ParsedStatement,
    cassie: &Cassie,
    session: &CassieSession,
    params: &mut [Value],
) -> Vec<(usize, i32)> {
    let temporal = session.binding_temporal_session().unwrap_or_default();
    cassie.with_parameter_input_scope(session, |scope| {
        canonicalize_strings_in_scope(parsed, (&cassie.catalog, scope), &temporal, params)
    })
}

/// [`canonicalize_string_parameters`] for the names that `scope` finds.
pub(super) fn canonicalize_strings_in_scope(
    parsed: &ParsedStatement,
    (catalog, scope): (&Catalog, &crate::catalog::FunctionInputScope<'_>),
    temporal: &crate::types::extended::temporal::TemporalSession,
    params: &mut [Value],
) -> Vec<(usize, i32)> {
    let mut contextual = Vec::new();
    if !params.iter().any(|value| matches!(value, Value::String(_))) {
        return contextual;
    }
    let oids = crate::sql::contextual_string_parameter_type_oids(parsed, catalog, scope);
    for (index, (param, oid)) in params.iter_mut().zip(oids).enumerate() {
        let Value::String(text) = param else {
            continue;
        };
        let canonical = match crate::sql::binder::parameter_data_type_for_oid(oid) {
            Some(DataType::Uuid) => {
                crate::types::uuid_text::parse(text).map(|uuid| uuid.to_string())
            }
            Some(DataType::Bytea) => crate::midge::row_blob::canonical_bytea_text(text).ok(),
            Some(data_type @ (DataType::Date | DataType::Time | DataType::Timestamp)) => {
                crate::types::stored_text::stored_text_in(text, &data_type, temporal)
            }
            Some(data_type @ DataType::Array(_)) => {
                let array =
                    crate::types::session_text::array_in_session(text, &data_type, temporal);
                if let Some(Ok(array)) = array {
                    *param = Value::Array(array);
                }
                continue;
            }
            _ => None,
        };
        if let Some(canonical) = canonical {
            *text = canonical;
            contextual.push((index, oid));
        }
    }
    contextual
}

/// Refuses a statement that names a parameter it has no value for, before any
/// part of it runs, as PostgreSQL does while it analyzes a statement.
///
/// The statement's text decides, so every statement kind is covered. In
/// `PREPARE` and in a routine definition `$n` is an argument of what the
/// statement defines.
pub(super) fn require_parameter_values(
    statement: &ParsedStatement,
    values: usize,
) -> Result<(), CassieError> {
    if matches!(
        statement.statement,
        QueryStatement::SessionObject(SessionObjectStatement::Prepare(_))
            | QueryStatement::CreateFunction(_)
            | QueryStatement::CreateProcedure(_)
    ) {
        return Ok(());
    }
    require_values_for_text(&statement.raw_sql, values)
}

/// Fails with `42P02` for a `$n` above `values` outside quoted text and
/// comments.
pub(super) fn require_values_for_text(sql: &str, values: usize) -> Result<(), CassieError> {
    // Nearly every statement has its values, so the text is lexed only when a
    // `$n` anywhere in it is above them.
    let exceeds = sql.split('$').skip(1).any(|rest| {
        let digits = rest
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..digits]
            .parse::<usize>()
            .is_ok_and(|number| number > values)
    });
    if !exceeds {
        return Ok(());
    }
    let mut missing = None;
    let _ = crate::sql::parser::substitute_positional_parameters(sql, |number| {
        if number > values {
            missing.get_or_insert(number);
        }
        None
    });
    let Some(number) = missing else {
        return Ok(());
    };
    Err(
        cassie_runtime::DiagnosticError::new("42P02", format!("there is no parameter ${number}"))
            .into(),
    )
}

pub(super) fn parameter_type_oids(params: &[Value]) -> Vec<i32> {
    params
        .iter()
        .map(|value| match value {
            Value::Null => 0,
            Value::Bool(_) => 16,
            Value::Int64(_) => 20,
            Value::Float64(_) => 701,
            Value::String(_) => 25,
            Value::Vector(_) => crate::sql::binder::VECTOR_PARAMETER_TYPE_OID,
            Value::Json(_) => 114,
            Value::Array(array) if super::enum_parameters::array_oid(array).is_some() => {
                super::enum_parameters::array_oid(array).unwrap_or(0)
            }
            Value::Array(array) => array
                .elements()
                .first()
                .and_then(|element| {
                    let element_oid = match element {
                        Value::Bool(_) => 16,
                        Value::Int64(_) => 20,
                        Value::Float64(_) => 701,
                        Value::String(_) => 25,
                        Value::Typed(typed) => i32::try_from(typed.wire_type_oid()).ok()?,
                        Value::Json(_) => 114,
                        Value::Vector(_) => Some(crate::sql::binder::VECTOR_PARAMETER_TYPE_OID)?,
                        Value::Array(_) | Value::Null => return None,
                    };
                    cassie_catalog::builtin_identity::builtin_array_oid(
                        u32::try_from(element_oid).ok()?,
                    )
                    .and_then(|oid| i32::try_from(oid).ok())
                })
                .unwrap_or(0),
            Value::Typed(typed) => i32::try_from(typed.wire_type_oid()).unwrap_or(0),
        })
        .collect()
}

pub(super) fn effective_parameter_type_oids(params: &[Value], declared: &[i32]) -> Vec<i32> {
    let mut oids = parameter_type_oids(params);
    for (oid, declared) in oids.iter_mut().zip(declared) {
        if crate::sql::binder::parameter_data_type_for_oid(*declared).is_some() {
            *oid = *declared;
        } else if *oid == 0 && matches!(*declared, 700 | 1700) {
            // Decoder-only numeric NULL keeps a numeric family at typed sinks.
            // Preserve the decoded family of nonNULL values and original wire OIDs.
            *oid = 701;
        }
    }
    oids
}

pub(super) fn parameter_shape_for_oids(oids: &[i32]) -> Vec<cassie_runtime::cache::ParameterShape> {
    use cassie_runtime::cache::ParameterShape;

    oids.iter()
        .map(
            |oid| match crate::sql::binder::parameter_data_type_for_oid(*oid) {
                Some(DataType::Boolean) => ParameterShape::Bool,
                Some(
                    DataType::SmallInt
                    | DataType::Int
                    | DataType::BigInt
                    | DataType::ObjectId(crate::types::ObjectIdKind::Oid),
                ) => ParameterShape::Int64,
                Some(DataType::Float) => ParameterShape::Float64,
                // A `reg*` parameter is an object name resolved by its cast.
                Some(
                    DataType::Name
                    | DataType::ObjectId(_)
                    | DataType::Extended(_)
                    | DataType::Text
                    | DataType::Char { .. }
                    | DataType::Varchar { .. }
                    | DataType::Uuid
                    | DataType::Bytea
                    | DataType::Date
                    | DataType::Time
                    | DataType::Timestamp
                    | DataType::JsonPath
                    | DataType::Composite(_)
                    | DataType::Domain(_)
                    | DataType::Enum(_),
                ) => ParameterShape::String,
                Some(DataType::Vector(Some(dimensions))) => ParameterShape::Vector(dimensions),
                Some(DataType::Vector(None)) => ParameterShape::Vector(0),
                Some(DataType::Array(_)) => ParameterShape::Array,
                Some(DataType::Json | DataType::Jsonb) => ParameterShape::Json,
                Some(DataType::Null) | None => ParameterShape::Null,
            },
        )
        .collect()
}

pub(super) fn parameter_cache_fingerprint(sql_fingerprint: u64, oids: &[i32]) -> u64 {
    if oids.is_empty() {
        sql_fingerprint
    } else {
        // A shared Value carrier does not identify an integer width, string
        // domain, or other SQL overload selected by the admitted parameter OIDs.
        crate::runtime::stable_fingerprint(&("parameter_oids_v1", sql_fingerprint, oids))
    }
}

pub(super) fn validate_plan_parameters(
    plan: &crate::planner::logical::LogicalPlan,
    catalog: &Catalog,
    context: &cassie_binder::BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    if parameter_types.is_empty() {
        return Ok(());
    }
    if crate::executor::plan_uses_function_including_views(plan, "coalesce", catalog)
        || matches!(
            plan.command,
            Some(
                crate::planner::logical::LogicalCommand::Insert(_)
                    | crate::planner::logical::LogicalCommand::Update(_)
                    | crate::planner::logical::LogicalCommand::Delete(_)
            )
        )
    {
        // Keep the existing contextual UUID, BYTEA and temporal parameter validation.
        crate::sql::binder::validate_coalesce_plan(plan, catalog, context, parameter_types, true)?;
    }
    crate::sql::binder::validate_boolean_parameter_plan(plan, catalog, context, parameter_types)
}

#[cfg(test)]
#[path = "query_parameters/occurrence_admission_tests.rs"]
mod occurrence_admission_tests;
