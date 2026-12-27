//! Bind the PostgreSQL implicit inputs to oid and regclass catalog functions.
use super::{coalesce_results::ResultTypes, source_bindings::cast_input, DataType, Expr};
use crate::sql::ast::FunctionCall;
use crate::sql::functions::{self, FunctionId};
use crate::types::ObjectIdKind;
use cassie_runtime::CassieError;

pub(super) fn coerce_catalog_inputs(
    function: &mut FunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let Some(metadata) = functions::function(&function.name) else {
        return Ok(());
    };
    match function.args.as_mut_slice() {
        [_, owner] if metadata.id == FunctionId::AclDefault => {
            coerce(&function.name, owner, ObjectIdKind::Oid, types)?;
        }
        [argument] => {
            if let Some(target) = functions::catalog_oid_input(metadata.id) {
                coerce(&function.name, argument, target, types)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Unknown inputs acquire the declared parameter type. Already typed inputs
/// must have an implicit cast to the target, independent of the value carrier.
pub(super) fn coerce(
    name: &str,
    argument: &mut Expr,
    target: ObjectIdKind,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if !matches!(argument, Expr::StringLiteral(_) | Expr::Null) {
        if let Some(source) = types.expression_type(argument) {
            if !accepts(&source, target) {
                return Err(cassie_runtime::DiagnosticError::new(
                    "42883",
                    format!("function {name}({}) does not exist", source.type_name()),
                )
                .into());
            }
        }
    }
    cast_input(argument, &DataType::ObjectId(target), types);
    Ok(())
}

pub(crate) fn accepts(source: &DataType, target: ObjectIdKind) -> bool {
    match source.flattened() {
        DataType::Null | DataType::SmallInt | DataType::Int | DataType::BigInt => true,
        DataType::Text | DataType::Varchar { .. } => target == ObjectIdKind::RegClass,
        DataType::ObjectId(kind) => {
            target == ObjectIdKind::Oid || *kind == target || *kind == ObjectIdKind::Oid
        }
        _ => false,
    }
}
