//! What evaluating an expression over one row can hold.
//!
//! Functions reserve the scratch of their own algorithms. This bounds what
//! passes between expressions: the copies of the operands, and their results.
use crate::executor::batch::RowAccess;
use crate::executor::filter::{self, Document, Selection};
use crate::sql::ast::Expr;
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{
    add, data_type_clone_bytes, mul, serialized_json_bytes, value_clone_bytes,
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

/// Bounds `expr`, given what each leaf copies, and what `part` says that an extraction
/// reads of a document it does not copy.
pub(crate) fn expression_work(
    expr: &Expr,
    leaf: &dyn Fn(&Expr) -> Result<Operand, CassieError>,
    part: &dyn Fn(&Expr) -> Result<Option<ExpressionWork>, CassieError>,
) -> Result<ExpressionWork, CassieError> {
    let bound = bound(expr, leaf, part)?;
    Ok(ExpressionWork {
        operands: bound.operands,
        result: bound.result.value,
    })
}

fn bound(
    expr: &Expr,
    leaf: &dyn Fn(&Expr) -> Result<Operand, CassieError>,
    part: &dyn Fn(&Expr) -> Result<Option<ExpressionWork>, CassieError>,
) -> Result<Bound, CassieError> {
    if let Some(part) = part(expr)? {
        return Ok(Bound {
            operands: part.operands,
            result: Operand::plain(part.result),
        });
    }
    let reads_values = matches!(expr, Expr::Function(_));
    let mut operands = 0;
    let mut result = leaf(expr)?.add(Operand::plain(RESULT_BYTES))?;
    expr.try_visit_children(|child| {
        let child = bound(child, leaf, part)?;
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

/// What `expr` holds if it extracts a part of a parsed document with constant selectors: the
/// text of that part, and its selectors. Holds for an evaluation with `controls`, which admits
/// the part as it is written. Numbers with an exponent can be longer than bounded here.
pub(crate) fn extracted_part<'a>(
    expr: &Expr,
    params: &[Value],
    document: &dyn Fn(&str) -> Option<&'a serde_json::Value>,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<ExpressionWork>, CassieError> {
    let Some(controls) = controls else {
        return Ok(None);
    };
    let bytes = match filter::constant_part(expr, params, document, controls)? {
        Selection::Part(Document::Parsed(part)) => {
            // JSONB writes a space after each comma and colon.
            let spaced = if part.is_array() || part.is_object() {
                2
            } else {
                1
            };
            mul(serialized_json_bytes(part)?, spaced)?
        }
        Selection::Missing => 0,
        Selection::Part(Document::Text(_)) | Selection::Unsupported => return Ok(None),
    };
    Ok(Some(ExpressionWork {
        operands: selector_bytes(expr, params)?,
        result: add(bytes, RESULT_BYTES)?,
    }))
}

/// The copies of the selectors in a chain of extractions.
fn selector_bytes(mut expr: &Expr, params: &[Value]) -> Result<usize, CassieError> {
    let mut bytes = 0;
    while let Expr::Binary { left, right, .. } = expr {
        let selector = add(own_operand(right, params)?.text, RESULT_BYTES)?;
        bytes = add(bytes, selector)?;
        expr = left;
    }
    Ok(bytes)
}

/// [`expression_work`] over the values of `row`, for an evaluation with `controls` if given.
pub(crate) fn row_expression_work<R: RowAccess + ?Sized>(
    expr: &Expr,
    params: &[Value],
    row: &R,
    controls: Option<&QueryExecutionControls>,
) -> Result<ExpressionWork, CassieError> {
    let leaf = |expr: &Expr| match expr {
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
    };
    let document = |name: &str| match row.get(name) {
        Some(Value::Json(document)) => Some(document),
        _ => None,
    };
    expression_work(expr, &leaf, &|expr| {
        extracted_part(expr, params, &document, controls)
    })
}

/// [`row_expression_work`] for a function called with `arguments`.
pub(crate) fn row_function_work<R: RowAccess + ?Sized>(
    arguments: &[Expr],
    row: &R,
    controls: Option<&QueryExecutionControls>,
) -> Result<ExpressionWork, CassieError> {
    arguments.iter().try_fold(
        ExpressionWork {
            operands: 0,
            result: RESULT_BYTES,
        },
        |work, argument| {
            let argument = row_expression_work(argument, &[], row, controls)?;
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
