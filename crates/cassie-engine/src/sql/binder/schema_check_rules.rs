//! What the expression of a CHECK can use.

use std::collections::HashSet;

use crate::catalog::Catalog;
use crate::executor::depends_on_statement;
use crate::sql::ast::{Expr, FunctionCall};
use cassie_runtime::{CassieError, DiagnosticError};

/// Refuses what `PostgreSQL` refuses in a CHECK, and the functions that give
/// another answer when the same row is checked again.
pub(super) fn validate(
    expression: &Expr,
    known_columns: &HashSet<String>,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    match expression {
        Expr::Column(name) if !known_columns.contains(name) => {
            return Err(CassieError::UndefinedColumn(name.clone()));
        }
        Expr::Param(_) => {
            return Err(CassieError::Unsupported(
                "a CHECK constraint cannot use a query parameter".into(),
            ));
        }
        Expr::Exists(_) | Expr::Subquery(_) => {
            return Err(CassieError::Unsupported(
                "cannot use subquery in check constraint".into(),
            ));
        }
        Expr::Function(function) => validate_function(function, catalog)?,
        _ => {}
    }
    expression.try_visit_children(|child| validate(child, known_columns, catalog))
}

fn validate_function(function: &FunctionCall, catalog: &Catalog) -> Result<(), CassieError> {
    let name = function.name.to_ascii_lowercase();
    if crate::sql::functions::is_aggregate_function(&name) {
        return Err(DiagnosticError::new(
            "42803",
            "aggregate functions are not allowed in check constraints",
        )
        .into());
    }
    if depends_on_statement(function) {
        return Err(CassieError::Unsupported(format!(
            "a CHECK constraint cannot call {name}(), whose value changes between statements"
        )));
    }
    if catalog.get_function(&function.name).is_some() {
        return Err(CassieError::Unsupported(format!(
            "a CHECK constraint cannot call the user-defined function {name}()"
        )));
    }
    Ok(())
}

pub(super) fn depends_on_session() -> CassieError {
    CassieError::Unsupported(
        "a CHECK constraint whose value depends on a setting of the session is not supported"
            .into(),
    )
}

/// Refuses what `PostgreSQL` refuses in the expression of a generated column.
pub(super) fn validate_generated(
    expression: &Expr,
    known_columns: &HashSet<String>,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    match expression {
        Expr::Column(name) if !known_columns.contains(name) => {
            return Err(CassieError::UndefinedColumn(name.clone()));
        }
        Expr::Param(_) => {
            return Err(CassieError::Unsupported(
                "a generated column cannot use a query parameter".into(),
            ));
        }
        Expr::Exists(_) | Expr::Subquery(_) => {
            return Err(CassieError::Unsupported(
                "cannot use subquery in column generation expression".into(),
            ));
        }
        Expr::Function(function) => {
            let name = function.name.to_ascii_lowercase();
            if crate::sql::functions::is_aggregate_function(&name) {
                return Err(DiagnosticError::new(
                    "42803",
                    "aggregate functions are not allowed in column generation expressions",
                )
                .into());
            }
            if depends_on_statement(function) {
                return Err(not_immutable());
            }
            if catalog.get_function(&function.name).is_some() {
                return Err(CassieError::Unsupported(format!(
                    "a generated column cannot call the user-defined function {name}()"
                )));
            }
        }
        _ => {}
    }
    expression.try_visit_children(|child| validate_generated(child, known_columns, catalog))
}

pub(super) fn not_immutable() -> CassieError {
    DiagnosticError::new("42P17", "generation expression is not immutable").into()
}
