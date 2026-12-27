//! The `int2vector` and `oidvector` columns of the catalogs. They hold text, as
//! clients read it, and work as arrays where a query needs one.
use super::coalesce_results::ResultTypes;
use crate::sql::ast::{BinaryOp, CastIdentity, Expr, FunctionCall};
use crate::types::{DataType, ObjectIdKind};

/// The columns and whether their elements are object identifiers.
const COLUMNS: &[(&str, bool)] = &[
    ("indkey", false),
    ("indoption", false),
    ("tgattr", false),
    ("indclass", true),
    ("indcollation", true),
    ("proargtypes", true),
];

/// The functions whose first argument is an array.
const FUNCTIONS: &[&str] = &[
    "_cassie_expand_array",
    "_cassie_subscripts",
    "array_dims",
    "array_length",
    "array_lower",
    "array_ndims",
    "array_position",
    "array_positions",
    "array_to_string",
    "array_upper",
    "cardinality",
    "unnest",
];

fn elements(name: &str) -> Option<bool> {
    let local = name.rsplit('.').next().unwrap_or(name);
    COLUMNS
        .iter()
        .find(|(column, _)| local.trim_matches('"') == *column)
        .map(|(_, holds_oids)| *holds_oids)
}

/// The type that the text of such a column has as an array.
pub(crate) fn array_type(expr: &Expr) -> Option<DataType> {
    let Expr::Column(name) = expr else {
        return None;
    };
    let element = if elements(name)? {
        DataType::ObjectId(ObjectIdKind::Oid)
    } else {
        DataType::SmallInt
    };
    Some(DataType::Array(Box::new(element)))
}

/// Whether an expression reads a column with one of these names.
pub(super) fn are_read(expr: &Expr) -> bool {
    expr.any_descendant_or_self(
        &mut |expr| matches!(expr, Expr::Column(name) if elements(name).is_some()),
    )
}

/// Reads such a column as an array where `expr` needs one.
pub(super) fn convert(expr: &mut Expr, types: &ResultTypes) {
    match expr {
        Expr::Binary {
            op: BinaryOp::Quantified { .. },
            right,
            ..
        } => to_array(right, types),
        Expr::ArraySubscript { array, .. } => to_array(array, types),
        _ => {}
    }
}

pub(super) fn convert_argument(function: &mut FunctionCall, types: &ResultTypes) {
    let name = function.name.to_ascii_lowercase();
    let local = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    if FUNCTIONS.contains(&local) {
        if let Some(argument) = function.args.first_mut() {
            to_array(argument, types);
        }
    }
}

fn to_array(expr: &mut Expr, types: &ResultTypes) {
    let Some(data_type) = array_type(expr) else {
        return;
    };
    // A column of a table can have the same name.
    if types.expression_type(expr) != Some(DataType::Text) {
        return;
    }
    let column = std::mem::replace(expr, Expr::Null);
    let numbers = Expr::Function(Box::new(FunctionCall {
        name: "_cassie_catalog_vector".to_owned(),
        args: vec![column],
        ..FunctionCall::default()
    }));
    *expr = Expr::Cast {
        expr: Box::new(numbers),
        data_type,
        source_type: Some(DataType::Array(Box::new(DataType::Int))),
        identity: CastIdentity::Scalar,
    };
}
