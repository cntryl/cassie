//! The `int2vector` and `oidvector` columns of the catalogs. They hold text, as
//! clients read it, and work as arrays where a query needs one.
use super::coalesce_results::ResultTypes;
use std::collections::HashMap;

use crate::sql::ast::{BinaryOp, CastIdentity, Expr, FunctionCall, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;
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
    elements(name).map(array_of)
}

fn array_of(holds_oids: bool) -> DataType {
    DataType::Array(Box::new(if holds_oids {
        DataType::ObjectId(ObjectIdKind::Oid)
    } else {
        DataType::SmallInt
    }))
}

/// The output columns of subqueries in `source` that are such a column under
/// another name, by the key of the column, and whether their elements are object
/// identifiers.
pub(super) fn renamed(source: &QuerySource) -> HashMap<String, bool> {
    let mut found = HashMap::new();
    collect_renamed(source, &mut found);
    found
}

fn collect_renamed(source: &QuerySource, found: &mut HashMap<String, bool>) {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect_renamed(left, found);
            collect_renamed(right, found);
        }
        QuerySource::Subquery { alias, select, .. } if select.set.is_none() => {
            let inner = renamed(&select.source);
            for item in &select.projection {
                let (SelectItem::Column { name, .. }
                | SelectItem::Expr {
                    expr: Expr::Column(name),
                    ..
                }) = item
                else {
                    continue;
                };
                let Some(holds_oids) = elements(name).or_else(|| inner.get(&key(name)).copied())
                else {
                    continue;
                };
                let output = item.output_name();
                if elements(&output).is_some() {
                    continue;
                }
                let qualifier = cassie_binder::aliases::qualifier(alias);
                for name in [
                    format!("{qualifier}.{output}"),
                    format!("{alias}.{output}"),
                    output,
                ] {
                    found.insert(key(&name), holds_oids);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn key(name: &str) -> String {
    ColumnIdentifierPath::from_field_name(name).field_lookup_key()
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
        // The type of an element decides about the operator that reads it.
        Expr::Binary { left, right, .. } => {
            for operand in [left, right] {
                if let Expr::ArraySubscript { array, .. } = &mut **operand {
                    to_array(array, types);
                }
            }
        }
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
    let renamed = match &*expr {
        Expr::Column(name) => types.renamed_vector(name).map(array_of),
        _ => None,
    };
    let Some(data_type) = array_type(expr).or(renamed) else {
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
