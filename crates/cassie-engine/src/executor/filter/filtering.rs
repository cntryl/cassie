//! Filtering with explicit statement execution controls.
use super::binary_expr::logical;
use super::evaluation::calls_function;
use super::{
    Batch, CassieSession, EvalContext, Expr, FunctionMeta, HashMap, QueryError, RowAccess,
    SearchContext, Value,
};
use std::sync::OnceLock;

#[path = "fixed_constants.rs"]
mod fixed_constants;

pub(crate) fn filter_rows<R>(
    rows: Vec<R>,
    expression: &Expr,
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<Vec<R>, QueryError>
where
    R: RowAccess,
{
    filter_rows_in_context(
        rows,
        expression,
        EvalContext {
            params,
            search_context,
            user_functions,
            local_args: None,
            session,
            exists: None,
            controls: None,
            memory: None,
            deletion_memory: None,
            results: None,
        },
    )
}

pub(super) fn filter_rows_in_context<R: RowAccess>(
    rows: Vec<R>,
    expression: &Expr,
    context: EvalContext<'_>,
) -> Result<Vec<R>, QueryError> {
    filter_rows_with_plan(rows, expression, context, &OnceLock::new())
}

fn filter_rows_with_plan<R: RowAccess>(
    rows: Vec<R>,
    expression: &Expr,
    context: EvalContext<'_>,
    plan: &OnceLock<logical::Plan>,
) -> Result<Vec<R>, QueryError> {
    let calls = calls_function(expression);
    let mut out = Vec::with_capacity(rows.len());
    for (lane, row) in rows.into_iter().enumerate() {
        if row_matches_in_context(&row, expression, context, lane, (plan, calls))? {
            out.push(row);
        }
    }
    Ok(out)
}

/// Whether `row`, lane `lane` of its batch, satisfies `expression`, for which
/// `calls` tells whether it has function results to hold.
fn row_matches_in_context<R: RowAccess>(
    row: &R,
    expression: &Expr,
    context: EvalContext<'_>,
    lane: usize,
    (plan, calls): (&OnceLock<logical::Plan>, bool),
) -> Result<bool, QueryError> {
    if let Some(controls) = context.controls {
        controls.check_interruption_at(lane)?;
    }
    if let Some(matched) = fast_integer_gte_param(row, expression, context.params) {
        return matched;
    }
    let row_controls = context.controls.or_else(|| {
        context
            .session
            .and_then(CassieSession::statement_execution_controls)
    });
    let memory = if context.deletion_memory.is_none() {
        row_controls.map(super::EvaluationMemory::new).transpose()?
    } else {
        None
    };
    let results = if calls && context.memory.is_none() {
        row_controls.map(super::EvaluationMemory::new).transpose()?
    } else {
        None
    };
    let current = EvalContext {
        deletion_memory: memory.as_ref().or(context.deletion_memory),
        results: results.as_ref().or(context.results),
        ..context
    };
    logical::filter(row, expression, current, plan)?.is_true()
}

fn fast_integer_gte_param<R: RowAccess>(
    row: &R,
    expression: &Expr,
    params: &[Value],
) -> Option<Result<bool, QueryError>> {
    let Expr::Binary { left, op, right } = expression else {
        return None;
    };
    if !matches!(op, cassie_sql::ast::BinaryOp::Gte) {
        return None;
    }
    let Expr::Column(name) = left.as_ref() else {
        return None;
    };
    let Expr::Param(index) = right.as_ref() else {
        return None;
    };
    let Value::Int64(bound) = params.get(*index)? else {
        return None;
    };
    let Value::Int64(actual) = row.get(name)? else {
        return None;
    };
    Some(Ok(actual >= bound))
}

/// Evaluates one exact SQL WHERE predicate against each candidate.
pub(crate) struct ControlledFilter<'a> {
    expression: &'a Expr,
    context: EvalContext<'a>,
    plan: OnceLock<logical::Plan>,
    calls: bool,
}

impl<'a> ControlledFilter<'a> {
    pub(crate) fn new(
        expression: &'a Expr,
        params: &'a [Value],
        search_context: Option<&'a SearchContext>,
        user_functions: &'a HashMap<String, FunctionMeta>,
        session: Option<&'a CassieSession>,
        controls: &'a cassie_runtime::controls::QueryExecutionControls,
    ) -> Self {
        Self {
            expression,
            plan: OnceLock::new(),
            calls: calls_function(expression),
            context: EvalContext {
                params,
                search_context,
                user_functions,
                local_args: None,
                session,
                exists: None,
                controls: Some(controls),
                memory: None,
                deletion_memory: None,
                results: None,
            },
        }
    }

    pub(crate) fn matches<R: RowAccess>(&self, row: &R) -> Result<bool, QueryError> {
        self.matches_at(row, 0)
    }

    /// [`Self::matches`] for lane `lane` of an operator loop, which reads the
    /// deadline only when it is due.
    pub(crate) fn matches_at<R: RowAccess>(
        &self,
        row: &R,
        lane: usize,
    ) -> Result<bool, QueryError> {
        row_matches_in_context(
            row,
            self.expression,
            self.context,
            lane,
            (&self.plan, self.calls),
        )
    }
}

pub(crate) fn filter_batches(
    batches: Vec<Batch>,
    expression: &Expr,
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let filter = ControlledFilter::new(
        expression,
        params,
        search_context,
        user_functions,
        session,
        controls,
    );
    let fixed = if batches.iter().map(Vec::len).sum::<usize>() > 1 {
        fixed_constants::fix(expression, filter.context, controls)?
    } else {
        None
    };
    let (expression, context) = match &fixed {
        Some(fixed) => (
            &fixed.expression,
            EvalContext {
                params: &fixed.params,
                ..filter.context
            },
        ),
        None => (expression, filter.context),
    };
    batches
        .into_iter()
        .map(|batch| filter_rows_with_plan(batch, expression, context, &filter.plan))
        .collect()
}
