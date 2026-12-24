//! Comparisons of whole rows, which compare two row values.

use super::{binary_operand_family, BinaryOp, CassieError, Expr};
use crate::sql::ast::{RowComparisonOp, NAMED_ROW_FUNCTION};

/// Refuses the comparisons of rows that PostgreSQL refuses: rows of different
/// widths, and columns whose types do not compare.
pub(super) fn validate(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    field_types: &crate::sql::FieldTypeMap,
) -> Result<(), CassieError> {
    if RowComparisonOp::from_binary(op).is_none() {
        return Ok(());
    }
    let (Some(left), Some(right)) = (columns(left), columns(right)) else {
        return Ok(());
    };
    if left.len() != right.len() {
        return Err(cassie_runtime::DiagnosticError::new(
            "42804",
            "cannot compare record types with different numbers of columns",
        )
        .into());
    }
    for (left, right) in left.into_iter().zip(right) {
        binary_operand_family(left, op, right, field_types)?;
    }
    Ok(())
}

/// The column values of a whole row, which an outer join may not find.
fn columns(expr: &Expr) -> Option<Vec<&Expr>> {
    match expr {
        Expr::Function(function) if function.name == NAMED_ROW_FUNCTION => {
            // Each value follows its column name.
            Some(function.args.iter().skip(1).step_by(2).collect())
        }
        Expr::Case {
            operand: None,
            branches,
            else_expr: None,
        } => match branches.as_slice() {
            [(_, row)] => columns(row),
            _ => None,
        },
        _ => None,
    }
}
