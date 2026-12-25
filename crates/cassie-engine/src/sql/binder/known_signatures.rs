//! Refuses a call of a built-in function that no overload of `PostgreSQL` accepts.
use super::super::coalesce_results::ResultTypes;
use super::builtin_signatures::SIGNATURES;
use crate::sql::ast::{Expr, FunctionCall};
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_runtime::{CassieError, DiagnosticError};

/// Checks the argument types of `function`.
///
/// # Errors
/// Returns `42883` when the function is a built-in one and none of its overloads
/// takes arguments of these types.
pub(in crate::sql::binder) fn require(
    function: &FunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let name = function.name.to_ascii_lowercase();
    let name = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    // The numeric overload resolves its unknowns and count in math_signatures.
    if name == "width_bucket" && function.args.len() == 4 {
        return Ok(());
    }
    let Ok(position) = SIGNATURES.binary_search_by(|(known, _)| (*known).cmp(name)) else {
        return Ok(());
    };
    if types.declared_function(&function.name).is_some()
        || function.args.iter().any(|argument| {
            matches!(argument, Expr::Function(inner)
                if inner.name == crate::sql::ast::VARIADIC_ARRAY_ARGUMENT_FUNCTION)
        })
    {
        return Ok(());
    }
    let arguments = function
        .args
        .iter()
        .map(|argument| match argument {
            // A parameter converts as the value that it gets.
            Expr::StringLiteral(_) | Expr::Null | Expr::Param(_) => None,
            argument => types
                .expression_type(argument)
                .filter(|data_type| *data_type != DataType::Null),
        })
        .collect::<Vec<_>>();
    let overloads = SIGNATURES[position].1;
    let mut candidates = overloads
        .split('|')
        .filter(|overload| takes(overload, arguments.len()))
        .peekable();
    // A wrong number of arguments has its own error.
    if candidates.peek().is_none() || candidates.any(|overload| accepts(overload, &arguments)) {
        return Ok(());
    }
    for argument in &function.args {
        check_written_value(argument)?;
    }
    let written = arguments
        .iter()
        .map(|argument| {
            argument
                .as_ref()
                .map_or_else(|| "unknown".to_owned(), super::super::values::pg_name)
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(DiagnosticError::new(
        "42883",
        format!("function {name}({written}) does not exist"),
    )
    .into())
}

/// A quoted value that its type refuses is the first error of a call.
fn check_written_value(argument: &Expr) -> Result<(), CassieError> {
    if let Expr::Cast {
        expr,
        data_type: DataType::Extended(kind),
        ..
    } = argument
    {
        if let Expr::StringLiteral(text) = expr.as_ref() {
            kind.parse_text(text).map_err(CassieError::TypeInput)?;
        }
    }
    Ok(())
}

fn takes(overload: &str, count: usize) -> bool {
    let mut declared = 0;
    let mut required = 0;
    for argument in overload.split_whitespace() {
        if argument.starts_with('*') {
            return count >= required;
        }
        declared += 1;
        required += usize::from(!argument.starts_with('?'));
    }
    (required..=declared).contains(&count)
}

fn accepts(overload: &str, arguments: &[Option<DataType>]) -> bool {
    let mut declared = overload.split_whitespace();
    let mut last = "";
    // The types that `anyelement` and `anycompatible` stand for so far.
    let mut same = Element::None;
    let mut compatible = DataType::Null;
    arguments.iter().all(|argument| {
        last = if last.starts_with('*') {
            last
        } else {
            declared.next().unwrap_or_default()
        };
        let Some(argument) = argument.as_ref().map(DataType::flattened) else {
            return true;
        };
        match last.trim_start_matches(['?', '*']) {
            "any" => true,
            "anynonarray" => !matches!(argument, DataType::Array(_)),
            "anyenum" => matches!(argument, DataType::Enum(_)),
            "record" => matches!(argument, DataType::Composite(_)),
            // The catalogs hold the expressions as text.
            "pg_node_tree" => matches!(argument, DataType::Text),
            "anyelement" => unify(&mut same, argument),
            "anyarray" => {
                matches!(argument, DataType::Array(element) if unify(&mut same, element))
            }
            "anycompatible" => widen(&mut compatible, argument),
            "anycompatiblearray" => {
                matches!(argument, DataType::Array(element) if widen(&mut compatible, element))
            }
            declared => match type_name(argument) {
                Some(name) => name == declared || converts(&name, declared),
                None => true,
            },
        }
    })
}

/// What the arguments so far say about `anyelement`.
enum Element {
    None,
    /// An argument of a type whose name is not known here.
    Unnamed,
    Named(String),
}

/// Whether `argument` is the type that an earlier argument had.
fn unify(found: &mut Element, argument: &DataType) -> bool {
    let name = type_name(argument);
    match found {
        Element::None => {
            *found = name.map_or(Element::Unnamed, Element::Named);
            true
        }
        Element::Unnamed => true,
        Element::Named(found) => name.is_none_or(|name| *found == name),
    }
}

/// Whether `argument` has a common type with the earlier arguments.
fn widen(common: &mut DataType, argument: &DataType) -> bool {
    let Some(next) = cassie_binder::conditional::common_case_type(common.clone(), argument.clone())
    else {
        return false;
    };
    *common = next;
    true
}

/// The name of a type in `pg_type`, for the types whose conversions are known.
fn type_name(data_type: &DataType) -> Option<String> {
    let name = match data_type.flattened() {
        DataType::Array(element) => return type_name(element).map(|name| format!("_{name}")),
        DataType::Boolean => "bool",
        DataType::SmallInt => "int2",
        DataType::Int => "int4",
        DataType::BigInt => "int8",
        DataType::Float => "float8",
        DataType::Extended(ExtendedType::Real) => "float4",
        DataType::Extended(ExtendedType::Numeric(_)) => "numeric",
        DataType::Text => "text",
        DataType::Varchar { .. } => "varchar",
        DataType::Char { .. } => "bpchar",
        DataType::Name => "name",
        DataType::Bytea => "bytea",
        DataType::Uuid => "uuid",
        DataType::Json => "json",
        DataType::Jsonb => "jsonb",
        DataType::Date | DataType::Extended(ExtendedType::Date) => "date",
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => "time",
        DataType::Extended(ExtendedType::TimeTz { .. }) => "timetz",
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => "timestamp",
        DataType::Extended(ExtendedType::TimestampTz { .. }) => "timestamptz",
        DataType::Extended(ExtendedType::Interval { .. }) => "interval",
        _ => return None,
    };
    Some(name.to_owned())
}

/// User routines accept the same implicit conversions as built-in overloads.
pub(in crate::sql::binder) fn accepts_argument(source: &DataType, target: &DataType) -> bool {
    if let (DataType::Array(source), DataType::Array(target)) =
        (source.flattened(), target.flattened())
    {
        return accepts_argument(source, target);
    }
    match (type_name(source), type_name(target)) {
        (Some(source), Some(target)) => source == target || converts(&source, &target),
        _ => true,
    }
}

/// The implicit casts in `pg_cast`.
fn converts(source: &str, target: &str) -> bool {
    let targets: &[&str] = match source {
        "int2" => &[
            "int4", "int8", "numeric", "float4", "float8", "oid", "regclass",
        ],
        "int4" => &["int8", "numeric", "float4", "float8", "oid", "regclass"],
        "int8" => &["numeric", "float4", "float8", "oid", "regclass"],
        "numeric" => &["float4", "float8"],
        "float4" => &["float8"],
        "text" => &["varchar", "bpchar", "name", "regclass"],
        "varchar" => &["text", "bpchar", "name", "regclass"],
        "bpchar" => &["text", "varchar", "name"],
        "name" => &["text"],
        "date" => &["timestamp", "timestamptz"],
        "timestamp" => &["timestamptz"],
        "time" => &["interval", "timetz"],
        _ => &[],
    };
    targets.contains(&target)
}
