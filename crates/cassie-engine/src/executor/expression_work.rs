//! What evaluating an expression over one row can hold.
//!
//! Functions reserve the scratch of their own algorithms. This bounds what
//! passes between expressions: the copies of the operands, and their results.
use crate::executor::batch::RowAccess;
use crate::sql::ast::Expr;
use crate::types::Value;
use cassie_runtime::memory::retained::{
    add, data_type_clone_bytes, serialized_json_bytes, value_clone_bytes,
};
use cassie_runtime::CassieError;

/// Smallest charge for one result, which may not depend on any input.
const RESULT_BYTES: usize = 64;

/// One value in the two forms that expressions pass on. They differ for JSON,
/// which operators read as text and functions as a tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Operand {
    pub(crate) text: usize,
    pub(crate) value: usize,
}

impl Operand {
    pub(crate) fn plain(bytes: usize) -> Self {
        Self {
            text: bytes,
            value: bytes,
        }
    }

    pub(crate) fn of(value: &Value) -> Result<Self, CassieError> {
        let bytes = value_clone_bytes(value)?;
        Ok(match value {
            Value::Json(json) => Self {
                text: serialized_json_bytes(json)?,
                value: bytes,
            },
            _ => Self::plain(bytes),
        })
    }

    fn add(self, other: Self) -> Result<Self, CassieError> {
        Ok(Self {
            text: add(self.text, other.text)?,
            value: add(self.value, other.value)?,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExpressionWork {
    /// Every operand that exists at some point of the evaluation.
    pub(crate) operands: usize,
    /// What the expression leaves, which can be as large as all it was given.
    pub(crate) result: usize,
}

struct Bound {
    operands: usize,
    result: Operand,
}

/// Bounds `expr`, given what each leaf copies.
pub(crate) fn expression_work(
    expr: &Expr,
    leaf: &dyn Fn(&Expr) -> Result<Operand, CassieError>,
) -> Result<ExpressionWork, CassieError> {
    let bound = bound(expr, leaf)?;
    Ok(ExpressionWork {
        operands: bound.operands,
        result: bound.result.value,
    })
}

fn bound(
    expr: &Expr,
    leaf: &dyn Fn(&Expr) -> Result<Operand, CassieError>,
) -> Result<Bound, CassieError> {
    let reads_values = matches!(expr, Expr::Function(_));
    let mut operands = 0;
    let mut result = leaf(expr)?.add(Operand::plain(RESULT_BYTES))?;
    expr.try_visit_children(|child| {
        let child = bound(child, leaf)?;
        let passed = if reads_values {
            child.result.value
        } else {
            child.result.text
        };
        operands = add(operands, add(child.operands, passed)?)?;
        result = result.add(child.result)?;
        Ok::<_, CassieError>(())
    })?;
    // Every other expression leaves JSON as text.
    if !matches!(expr, Expr::Column(_) | Expr::Param(_) | Expr::Function(_)) {
        result.value = result.text;
    }
    Ok(Bound { operands, result })
}

/// [`expression_work`] over the values of `row`.
pub(crate) fn row_expression_work<R: RowAccess + ?Sized>(
    expr: &Expr,
    params: &[Value],
    row: &R,
) -> Result<ExpressionWork, CassieError> {
    expression_work(expr, &|expr| match expr {
        Expr::Column(name) => match row.get(name) {
            Some(value) => Operand::of(value),
            // A reference to a whole row copies each of its values.
            None => row
                .entries()
                .iter()
                .try_fold(0, |bytes, (_, value)| add(bytes, value_clone_bytes(value)?))
                .map(Operand::plain),
        },
        _ => own_operand(expr, params),
    })
}

/// [`row_expression_work`] for a function called with `arguments`.
pub(crate) fn row_function_work<R: RowAccess + ?Sized>(
    arguments: &[Expr],
    row: &R,
) -> Result<ExpressionWork, CassieError> {
    arguments.iter().try_fold(
        ExpressionWork {
            operands: 0,
            result: RESULT_BYTES,
        },
        |work, argument| {
            let argument = row_expression_work(argument, &[], row)?;
            Ok(ExpressionWork {
                operands: add(work.operands, add(argument.operands, argument.result)?)?,
                result: add(work.result, argument.result)?,
            })
        },
    )
}

/// What `expr` itself copies, without its operands.
pub(crate) fn own_operand(expr: &Expr, params: &[Value]) -> Result<Operand, CassieError> {
    match expr {
        Expr::StringLiteral(text) | Expr::NumericLiteral(text) => Ok(Operand::plain(text.len())),
        Expr::Cast {
            data_type,
            source_type,
            ..
        } => add(
            data_type_clone_bytes(data_type)?,
            source_type.as_ref().map_or(Ok(0), data_type_clone_bytes)?,
        )
        .map(Operand::plain),
        Expr::Collate { collation, .. } => Ok(Operand::plain(collation.len())),
        Expr::Param(index) => params
            .get(*index)
            .map_or(Ok(Operand::default()), Operand::of),
        _ => Ok(Operand::default()),
    }
}

#[cfg(test)]
#[path = "expression_work_tests.rs"]
mod tests;
