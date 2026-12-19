//! Engine adapter for row-evaluated regular-expression functions.
//!
//! Pure pattern evaluation lives in `cassie_expressions::regex`; this module only
//! collects row-bound arguments and maps the expression-level error into the executor.

use crate::executor::QueryError;
use cassie_core::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_sql::functions::FunctionId;

#[path = "pattern_arguments.rs"]
mod pattern_arguments;

pub(super) fn evaluate_expression<R: crate::executor::batch::RowAccess + ?Sized>(
    function: &crate::sql::ast::FunctionCall,
    row: &R,
    context: crate::executor::filter::EvalContext<'_>,
) -> Option<Result<Value, QueryError>> {
    let metadata = cassie_sql::functions::function(&function.name)?;
    if !matches!(
        metadata.id,
        FunctionId::RegexpLike
            | FunctionId::RegexpCount
            | FunctionId::RegexpReplace
            | FunctionId::SimilarToEscape
            | FunctionId::QuantifiedPattern
    ) {
        return None;
    }
    let controls = context.controls.or_else(|| {
        context
            .session
            .and_then(crate::app::CassieSession::statement_execution_controls)
    });
    Some(
        pattern_arguments::collect(function, row, context, controls)
            .and_then(|arguments| {
                evaluate(metadata.id, &arguments.values, controls).expect("selected pattern function")
            }),
    )
}

pub(super) fn evaluate(
    function: FunctionId,
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Option<Result<Value, QueryError>> {
    cassie_expressions::regex::evaluate(function, arguments, controls)
        .map(|result| result.map_err(QueryError::from))
}
