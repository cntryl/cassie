//! `->`, `->>`, `#>` and `#>>` on a document that the row holds in parsed form (#2056).
//!
//! The selectors are followed in the parsed document, and only the selected part becomes
//! text. A row pays for the fields it extracts and not for its document at each of them.
use super::super::{column_value_ref, EvaluationMemory};
use super::{
    eval_scalar_with_context, execution_controls, extract_from_text, json_delete, BinaryOp,
    EvalContext, Expr, JsonOperator, QueryError, RowAccess, ScalarValue,
};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use json_delete::{ConstantSelector, Document, Selection};

#[cfg(test)]
#[path = "json_extract_tree_tests.rs"]
mod tests;

/// The value of one extraction, before its result is written.
enum Extracted<'a> {
    /// SQL NULL: an operand is NULL, or the document has no such part.
    Missing,
    /// `canonical` states that an operator so far read JSONB, whose text has one spelling.
    Part {
        value: &'a serde_json::Value,
        canonical: bool,
    },
    /// The result of an operator that only the text form could evaluate.
    Text(ScalarValue),
}

struct Extraction<'a, 'b, R: ?Sized> {
    row: &'a R,
    context: EvalContext<'a>,
    document: &'a serde_json::Value,
    controls: &'b QueryExecutionControls,
    owner: &'b EvaluationMemory,
}

/// Evaluates an extraction whose leftmost operand is a parsed document of the row or of the
/// parameters. Returns `None`, with nothing evaluated, for every other expression.
pub(super) fn evaluate<R: RowAccess + ?Sized>(
    row: &R,
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    context: EvalContext<'_>,
) -> Result<Option<ScalarValue>, QueryError> {
    let Some(operator) = JsonOperator::of(op) else {
        return Ok(None);
    };
    let Some(controls) = execution_controls(context) else {
        return Ok(None);
    };
    let Some(document) = parsed_document(row, left, context) else {
        return Ok(None);
    };
    // A plain scan has no owner for expression results. The part is then admitted while it
    // is written, and its text is handed over uncharged like every other scalar of the row.
    let scoped;
    let owner = if let Some(owner) = context.deletion_memory {
        owner
    } else {
        scoped = EvaluationMemory::new(controls)?;
        &scoped
    };
    let extraction = Extraction {
        row,
        context,
        document,
        controls,
        owner,
    };
    match extraction.apply(left, operator, right)? {
        Extracted::Missing => Ok(Some(ScalarValue::Null)),
        Extracted::Part { value, canonical } => {
            json_delete::render_part(value, operator.as_text, canonical, controls, owner).map(Some)
        }
        Extracted::Text(value) => Ok(Some(value)),
    }
}

/// The parsed document that a chain of `->` and `#>` starts from.
fn parsed_document<'a, R: RowAccess + ?Sized>(
    row: &'a R,
    mut expression: &Expr,
    context: EvalContext<'a>,
) -> Option<&'a serde_json::Value> {
    while let Expr::Binary {
        left,
        op: BinaryOp::JsonExtract { as_text: false, .. },
        ..
    } = expression
    {
        expression = left;
    }
    let value = match expression {
        Expr::Column(name) => column_value_ref(row, name, context.local_args)?,
        Expr::Param(index) => context.params.get(*index)?,
        _ => return None,
    };
    match value {
        Value::Json(document) => Some(document),
        _ => None,
    }
}

/// What a chain of extractions reads, when its selectors are constants and `document` has the
/// parsed document of its column. `Unsupported` stands for every other expression.
pub(crate) fn constant_part<'a>(
    expression: &Expr,
    params: &[Value],
    document: &dyn Fn(&str) -> Option<&'a serde_json::Value>,
    controls: &QueryExecutionControls,
) -> Result<Selection<'a>, QueryError> {
    let Expr::Binary { left, op, right } = expression else {
        return Ok(Selection::Unsupported);
    };
    let Some(operator) = JsonOperator::of(op) else {
        return Ok(Selection::Unsupported);
    };
    // Evaluation computes every selector, also those after a step that finds nothing.
    let selector = match right.as_ref() {
        Expr::StringLiteral(text) => Some(ConstantSelector::Text(text)),
        Expr::IntegerLiteral(index) => Some(ConstantSelector::Index(*index)),
        Expr::Null => None,
        Expr::Param(index) => match params.get(*index) {
            Some(Value::String(text)) => Some(ConstantSelector::Text(text)),
            Some(Value::Int64(index)) => Some(ConstantSelector::Index(*index)),
            _ => return Ok(Selection::Unsupported),
        },
        _ => return Ok(Selection::Unsupported),
    };
    let from = match left.as_ref() {
        Expr::Column(name) => document(name).map(Document::Parsed),
        Expr::Binary {
            op: BinaryOp::JsonExtract { as_text: false, .. },
            ..
        } => match constant_part(left, params, document, controls)? {
            Selection::Part(part) => Some(part),
            other => return Ok(other),
        },
        _ => None,
    };
    match (from, selector) {
        (None, _) => Ok(Selection::Unsupported),
        (Some(_), None) => Ok(Selection::Missing),
        (Some(document), Some(selector)) => {
            json_delete::select_constant(document, selector, operator, controls)
        }
    }
}

impl<'a, R: RowAccess + ?Sized> Extraction<'a, '_, R> {
    fn apply(
        &self,
        left: &Expr,
        operator: JsonOperator,
        right: &Expr,
    ) -> Result<Extracted<'a>, QueryError> {
        let inner = match left {
            Expr::Binary { left, op, right } => JsonOperator::of(op).map(|op| (left, op, right)),
            _ => None,
        };
        let from = match inner {
            Some((left, operator, right)) => self.apply(left, operator, right)?,
            None => Extracted::Part {
                value: self.document,
                canonical: false,
            },
        };
        let selector = eval_scalar_with_context(self.row, right, self.context)?;
        let (value, canonical) = match from {
            Extracted::Missing => return Ok(Extracted::Missing),
            Extracted::Text(value) => return self.apply_to_text(value, operator, &selector),
            Extracted::Part { value, canonical } => (value, canonical),
        };
        if matches!(selector, ScalarValue::Null) {
            return Ok(Extracted::Missing);
        }
        let document = Document::Parsed(value);
        match json_delete::select_part(document, &selector, operator, self.controls)? {
            Selection::Missing => Ok(Extracted::Missing),
            Selection::Part(Document::Parsed(value)) => Ok(Extracted::Part {
                value,
                canonical: canonical || operator.jsonb,
            }),
            // The text form reports the error of a selector that does not apply.
            Selection::Part(Document::Text(_)) | Selection::Unsupported => {
                let text =
                    json_delete::render_part(value, false, canonical, self.controls, self.owner)?;
                self.apply_to_text(text, operator, &selector)
            }
        }
    }

    fn apply_to_text(
        &self,
        document: ScalarValue,
        operator: JsonOperator,
        selector: &ScalarValue,
    ) -> Result<Extracted<'a>, QueryError> {
        extract_from_text(
            document,
            operator,
            selector,
            self.context,
            Some(self.controls),
        )
        .map(Extracted::Text)
    }
}
