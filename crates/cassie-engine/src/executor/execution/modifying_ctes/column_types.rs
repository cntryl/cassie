//! The types that the columns of a `WITH` query keep when its rows travel as
//! parameters. A parameter alone has no type, and its reader would calculate
//! with the text of a date.
use super::{Cassie, CassieSession, DataType, Expr, QueryError};
use crate::catalog::Catalog;
use crate::sql::ast::CastIdentity;
use crate::sql::binder::parameter_data_type_for_oid_in_database;
use crate::types::extended::ExtendedType;
use cassie_runtime::{CassieError, ColumnMeta, DiagnosticError, QueryResult};

/// The declared type of each column of `returned`. A column whose type is no
/// longer there fails the statement, rather than pass its values on without it.
pub(super) fn declared(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    returned: &QueryResult,
) -> Result<Vec<DataType>, QueryError> {
    let database = session
        .and_then(|session| session.database.as_deref())
        .unwrap_or(&cassie.default_database);
    returned
        .columns()
        .iter()
        .map(|column| {
            column_type(column, &cassie.catalog, database).ok_or_else(|| {
                let message = format!("type \"{}\" does not exist", column.data_type);
                CassieError::from(DiagnosticError::new("42704", message)).into()
            })
        })
        .collect()
}

fn column_type(column: &ColumnMeta, catalog: &Catalog, database: &str) -> Option<DataType> {
    if let Some(record) = &column.record_type {
        let record = DataType::Composite(record.clone());
        return Some(if column.is_record {
            record
        } else {
            DataType::Array(Box::new(record))
        });
    }
    if column.type_oid == DataType::Null.type_oid() {
        // An output column of constants without a type is text.
        return Some(DataType::Text);
    }
    // Some catalog columns have an OID that stands for no type of a value, so
    // the name of a built-in type says more than it.
    let named = column
        .enum_element_oid
        .is_none()
        .then(|| DataType::parse_sql(&column.data_type).ok())
        .flatten()
        .filter(|named| named.atttypmod() == column.atttypmod);
    named.or_else(|| {
        let oid = i32::try_from(column.type_oid).ok()?;
        parameter_data_type_for_oid_in_database(oid, catalog, database)
    })
}

/// `value`, which has `data_type`. Only a number is converted: a row that
/// `RETURNING` gives can hold the integer that was written for a fraction. A
/// `REAL` value is always held as one.
pub(super) fn carried(value: Expr, data_type: &DataType) -> Expr {
    let is_number = matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Extended(ExtendedType::Numeric(_))
    );
    Expr::Cast {
        expr: Box::new(value),
        data_type: data_type.clone(),
        source_type: None,
        identity: if is_number {
            CastIdentity::Scalar
        } else {
            CastIdentity::Carried
        },
    }
}

#[cfg(test)]
#[path = "column_types_tests.rs"]
mod tests;
