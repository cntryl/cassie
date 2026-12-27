//! Scalar catalog helpers using existing primitive input and result types.
use super::{FunctionArity, FunctionId, FunctionReturnType, ScalarFunction};

/// The declared result type of a system catalog function, which does not
/// depend on its arguments.
#[must_use]
pub fn result_type(id: FunctionId) -> Option<crate::types::DataType> {
    [
        FUNCTIONS,
        super::session_catalog::FUNCTIONS,
        super::object_identity::FUNCTIONS,
        super::sequences::FUNCTIONS,
        super::advisory::FUNCTIONS,
        super::runtime::FUNCTIONS,
    ]
    .into_iter()
    .flatten()
    .find(|function| function.id == id)
    .and_then(|function| function.return_type.fixed_type())
}

pub(super) const FUNCTIONS: &[ScalarFunction] = &[
    ScalarFunction {
        id: FunctionId::PgTypeIsVisible,
        name: "pg_type_is_visible",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgFunctionIsVisible,
        name: "pg_function_is_visible",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgConversionIsVisible,
        name: "pg_conversion_is_visible",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgTablespaceLocation,
        name: "pg_tablespace_location",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgRelationSize,
        name: "pg_table_size",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgRelationSize,
        name: "pg_relation_size",
        arity: FunctionArity::Range { min: 1, max: 2 },
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgRelationSize,
        name: "pg_indexes_size",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgRelationSize,
        name: "pg_total_relation_size",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgDatabaseSize,
        name: "pg_database_size",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgCharToEncoding,
        name: "pg_char_to_encoding",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Int,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgSizeBytes,
        name: "pg_size_bytes",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::BigInt,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgSizePretty,
        name: "pg_size_pretty",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionArguments,
        name: "pg_get_function_arguments",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionArguments,
        name: "pg_catalog.pg_get_function_arguments",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionIdentityArguments,
        name: "pg_get_function_identity_arguments",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionIdentityArguments,
        name: "pg_catalog.pg_get_function_identity_arguments",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionResult,
        name: "pg_get_function_result",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgGetFunctionResult,
        name: "pg_catalog.pg_get_function_result",
        arity: FunctionArity::Exact(1),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgInputIsValid,
        name: "pg_input_is_valid",
        arity: FunctionArity::Exact(2),
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    ScalarFunction {
        id: FunctionId::PgInputIsValid,
        name: "pg_catalog.pg_input_is_valid",
        arity: FunctionArity::Exact(2),
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
];
