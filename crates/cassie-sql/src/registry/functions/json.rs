//! Finite JSON inspection functions over the selected native document identities.
use super::{FunctionArity, FunctionId, FunctionReturnType, ScalarFunction};

/// Whether a call uses one of the built-in SQL/JSON object array constructors.
#[must_use]
#[doc(hidden)]
pub fn is_standard_object(name: &str) -> bool {
    let (schema, function) = name
        .rsplit_once('.')
        .map_or((None, name), |(schema, function)| (Some(schema), function));
    schema.is_none_or(|schema| schema.eq_ignore_ascii_case("pg_catalog"))
        && (function.eq_ignore_ascii_case("json_object")
            || function.eq_ignore_ascii_case("jsonb_object"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonFunction {
    Typeof(bool),
    ArrayLength(bool),
    Exists(bool),
    SqlExists,
    SqlValue,
    SqlQuery,
    IsJson,
    SqlInput,
    ObjectKeys(bool),
    BuildObject(bool),
    BuildArray(bool),
    ToJson(bool),
    /// `row_to_json(record [, pretty])`.
    RowToJson,
    Set,
    SetLax,
    Insert,
    StripNulls(bool),
    Pretty,
    ExtractPath {
        binary: bool,
        as_text: bool,
    },
    VariadicArray,
    PathMatch,
    PathExists,
    PathQueryArray,
    PathQueryFirst,
    PathMatchTz,
    PathExistsTz,
    PathQueryArrayTz,
    PathQueryFirstTz,
}

pub(super) const FUNCTIONS: &[ScalarFunction] = &[
    extraction("json_extract_path", false, false),
    extraction("jsonb_extract_path", true, false),
    extraction("json_extract_path_text", false, true),
    extraction("jsonb_extract_path_text", true, true),
    function(
        crate::sql::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION,
        JsonFunction::VariadicArray,
        FunctionReturnType::TextArray,
        1,
    ),
    function(
        "json_typeof",
        JsonFunction::Typeof(false),
        FunctionReturnType::Text,
        1,
    ),
    function(
        "jsonb_typeof",
        JsonFunction::Typeof(true),
        FunctionReturnType::Text,
        1,
    ),
    function(
        "json_array_length",
        JsonFunction::ArrayLength(false),
        FunctionReturnType::Int,
        1,
    ),
    function(
        "jsonb_array_length",
        JsonFunction::ArrayLength(true),
        FunctionReturnType::Int,
        1,
    ),
    function(
        "jsonb_exists_any",
        JsonFunction::Exists(false),
        FunctionReturnType::Boolean,
        2,
    ),
    function(
        "jsonb_exists_all",
        JsonFunction::Exists(true),
        FunctionReturnType::Boolean,
        2,
    ),
    function(
        "_cassie_json_exists",
        JsonFunction::SqlExists,
        FunctionReturnType::Boolean,
        3,
    ),
    function(
        "_cassie_json_value",
        JsonFunction::SqlValue,
        FunctionReturnType::Text,
        7,
    ),
    function(
        "_cassie_json_query",
        JsonFunction::SqlQuery,
        FunctionReturnType::Jsonb,
        7,
    ),
    function(
        "_cassie_is_json",
        JsonFunction::IsJson,
        FunctionReturnType::Boolean,
        3,
    ),
    function(
        "_cassie_json_input",
        JsonFunction::SqlInput,
        FunctionReturnType::Json,
        2,
    ),
    function(
        "json_object_keys",
        JsonFunction::ObjectKeys(false),
        FunctionReturnType::Text,
        1,
    ),
    function(
        "jsonb_object_keys",
        JsonFunction::ObjectKeys(true),
        FunctionReturnType::Text,
        1,
    ),
    constructor(
        "json_build_object",
        JsonFunction::BuildObject(false),
        false,
        false,
    ),
    constructor(
        "json_object",
        JsonFunction::BuildObject(false),
        false,
        false,
    ),
    constructor("jsonb_object", JsonFunction::BuildObject(true), true, false),
    constructor(
        "jsonb_build_object",
        JsonFunction::BuildObject(true),
        true,
        false,
    ),
    constructor(
        "json_build_array",
        JsonFunction::BuildArray(false),
        false,
        false,
    ),
    constructor("json_array", JsonFunction::BuildArray(false), false, false),
    constructor(
        crate::sql::ast::JSON_ARRAY_NULL_ON_NULL,
        JsonFunction::BuildArray(false),
        false,
        false,
    ),
    constructor(
        crate::sql::ast::JSONB_ARRAY_NULL_ON_NULL,
        JsonFunction::BuildArray(true),
        true,
        false,
    ),
    constructor(
        crate::sql::ast::JSONB_ARRAY_ABSENT_ON_NULL,
        JsonFunction::BuildArray(true),
        true,
        false,
    ),
    constructor(
        "jsonb_build_array",
        JsonFunction::BuildArray(true),
        true,
        false,
    ),
    constructor("array_to_json", JsonFunction::ToJson(false), false, true),
    constructor("to_json", JsonFunction::ToJson(false), false, true),
    constructor("to_jsonb", JsonFunction::ToJson(true), true, true),
    ScalarFunction {
        id: FunctionId::Json(JsonFunction::RowToJson),
        name: "row_to_json",
        arity: FunctionArity::Range { min: 1, max: 2 },
        return_type: FunctionReturnType::Json,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    mutation(
        "jsonb_set",
        JsonFunction::Set,
        FunctionReturnType::Jsonb,
        3,
        4,
    ),
    mutation(
        "jsonb_set_lax",
        JsonFunction::SetLax,
        FunctionReturnType::Jsonb,
        3,
        5,
    ),
    mutation(
        "jsonb_insert",
        JsonFunction::Insert,
        FunctionReturnType::Jsonb,
        3,
        4,
    ),
    mutation(
        "json_strip_nulls",
        JsonFunction::StripNulls(false),
        FunctionReturnType::Json,
        1,
        2,
    ),
    mutation(
        "jsonb_strip_nulls",
        JsonFunction::StripNulls(true),
        FunctionReturnType::Jsonb,
        1,
        2,
    ),
    function(
        "jsonb_pretty",
        JsonFunction::Pretty,
        FunctionReturnType::Text,
        1,
    ),
    function(
        "jsonb_path_match",
        JsonFunction::PathMatch,
        FunctionReturnType::Boolean,
        2,
    ),
    path_function(
        "jsonb_path_exists",
        JsonFunction::PathExists,
        FunctionReturnType::Boolean,
    ),
    path_function(
        "jsonb_path_query_array",
        JsonFunction::PathQueryArray,
        FunctionReturnType::Jsonb,
    ),
    path_function(
        "jsonb_path_query_first",
        JsonFunction::PathQueryFirst,
        FunctionReturnType::Jsonb,
    ),
    path_function(
        "jsonb_path_match_tz",
        JsonFunction::PathMatchTz,
        FunctionReturnType::Boolean,
    ),
    path_function(
        "jsonb_path_exists_tz",
        JsonFunction::PathExistsTz,
        FunctionReturnType::Boolean,
    ),
    path_function(
        "jsonb_path_query_array_tz",
        JsonFunction::PathQueryArrayTz,
        FunctionReturnType::Jsonb,
    ),
    path_function(
        "jsonb_path_query_first_tz",
        JsonFunction::PathQueryFirstTz,
        FunctionReturnType::Jsonb,
    ),
    path_function(
        "jsonb_path_query_tz",
        JsonFunction::PathQueryFirstTz,
        FunctionReturnType::Jsonb,
    ),
    path_function(
        "jsonb_path_query",
        JsonFunction::PathQueryFirst,
        FunctionReturnType::Jsonb,
    ),
];

#[must_use]
pub fn is_variadic_array_argument<A>(expression: &crate::sql::ast::Expr<A>) -> bool {
    matches!(
        expression,
        crate::sql::ast::Expr::Function(function)
            if function.name.eq_ignore_ascii_case(
                crate::sql::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION
            )
    )
}

const fn extraction(name: &'static str, binary: bool, as_text: bool) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::Json(JsonFunction::ExtractPath { binary, as_text }),
        name,
        arity: FunctionArity::AtLeast(2),
        return_type: if as_text {
            FunctionReturnType::Text
        } else if binary {
            FunctionReturnType::Jsonb
        } else {
            FunctionReturnType::Json
        },
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

const fn function(
    name: &'static str,
    kind: JsonFunction,
    return_type: FunctionReturnType,
    arity: usize,
) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::Json(kind),
        name,
        arity: FunctionArity::Exact(arity),
        return_type,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

const fn path_function(
    name: &'static str,
    kind: JsonFunction,
    return_type: FunctionReturnType,
) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::Json(kind),
        name,
        arity: FunctionArity::Range { min: 2, max: 4 },
        return_type,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

const fn constructor(
    name: &'static str,
    kind: JsonFunction,
    binary: bool,
    scalar: bool,
) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::Json(kind),
        name,
        arity: if scalar {
            FunctionArity::Exact(1)
        } else {
            FunctionArity::AtLeast(0)
        },
        return_type: if binary {
            FunctionReturnType::Jsonb
        } else {
            FunctionReturnType::Json
        },
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

const fn mutation(
    name: &'static str,
    kind: JsonFunction,
    return_type: FunctionReturnType,
    min: usize,
    max: usize,
) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::Json(kind),
        name,
        arity: FunctionArity::Range { min, max },
        return_type,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

#[must_use]
pub const fn inputs(kind: JsonFunction) -> Option<&'static [i32]> {
    match kind {
        JsonFunction::Typeof(false)
        | JsonFunction::ArrayLength(false)
        | JsonFunction::ObjectKeys(false) => Some(&[114]),
        JsonFunction::Typeof(true) | JsonFunction::ArrayLength(true) | JsonFunction::Pretty => {
            Some(&[3802])
        }
        JsonFunction::Exists(_) => Some(&[3802, 1009]),
        JsonFunction::VariadicArray => Some(&[1009]),
        JsonFunction::SqlExists => Some(&[3802, 4072, 25]),
        JsonFunction::SqlValue => Some(&[3802, 4072, 25, 25, 25, 25, 25]),
        JsonFunction::SqlQuery => Some(&[3802, 4072, 25, 25, 3802, 25, 3802]),
        JsonFunction::SqlInput => Some(&[25, 16]),
        JsonFunction::ObjectKeys(true) => Some(&[3802]),
        JsonFunction::Set | JsonFunction::Insert => Some(&[3802, 1009, 3802, 16]),
        JsonFunction::SetLax => Some(&[3802, 1009, 3802, 16, 25]),
        JsonFunction::PathMatch => Some(&[3802, 4072]),
        JsonFunction::PathExists
        | JsonFunction::PathQueryArray
        | JsonFunction::PathQueryFirst
        | JsonFunction::PathMatchTz
        | JsonFunction::PathExistsTz
        | JsonFunction::PathQueryArrayTz
        | JsonFunction::PathQueryFirstTz => Some(&[3802, 4072, 3802, 16]),
        JsonFunction::StripNulls(false) => Some(&[114, 16]),
        JsonFunction::StripNulls(true) => Some(&[3802, 16]),
        JsonFunction::BuildObject(_)
        | JsonFunction::BuildArray(_)
        | JsonFunction::ToJson(_)
        | JsonFunction::RowToJson
        | JsonFunction::IsJson
        | JsonFunction::ExtractPath { .. } => None,
    }
}
