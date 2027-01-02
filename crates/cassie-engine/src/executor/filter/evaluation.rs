//! Scalar entry points and private ownership for generated-source arguments.
use super::{
    eval_scalar_with_context, evaluate_expr_value_with_context, CassieSession, EvalContext, Expr,
    FunctionMeta, HashMap, QueryError, RowAccess, ScalarValue, SearchContext, Value,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use std::cell::RefCell;

pub(crate) struct EvaluationMemory(RefCell<QueryMemoryReservation>);

pub(crate) fn value_workspace_bytes(value: &Value) -> Result<usize, QueryError> {
    super::cast_admission::value_workspace_bytes(value)
}

impl EvaluationMemory {
    pub(crate) fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Ok(Self(RefCell::new(controls.reserve_query_memory(0)?)))
    }
    pub(crate) fn from_reservation(reservation: QueryMemoryReservation) -> Self {
        Self(RefCell::new(reservation))
    }
    pub(crate) fn grow(&self, bytes: usize) -> Result<(), QueryError> {
        self.0.borrow_mut().try_grow(bytes).map_err(Into::into)
    }
    pub(crate) fn scope(&self, bytes: usize) -> Result<EvaluationMemoryScope<'_>, QueryError> {
        let retained_bytes = self.bytes();
        self.grow(bytes)?;
        Ok(EvaluationMemoryScope {
            memory: self,
            retained_bytes,
            admitted_bytes: bytes,
        })
    }
    pub(crate) fn belongs_to(&self, controls: &QueryExecutionControls) -> bool {
        self.0.borrow().belongs_to(controls)
    }
    pub(crate) fn adopt(&self, reservation: QueryMemoryReservation) {
        self.0.borrow_mut().absorb(reservation);
    }
    pub(crate) fn bytes(&self) -> usize {
        self.0.borrow().bytes()
    }
    pub(crate) fn shrink_to(&self, bytes: usize) {
        self.0.borrow_mut().shrink_to(bytes);
    }
    pub(crate) fn into_reservation(self) -> QueryMemoryReservation {
        self.0.into_inner()
    }
}

pub(crate) struct EvaluationMemoryScope<'a> {
    memory: &'a EvaluationMemory,
    retained_bytes: usize,
    admitted_bytes: usize,
}

impl EvaluationMemoryScope<'_> {
    pub(crate) fn ensure_admitted(&mut self, bytes: usize) -> Result<(), QueryError> {
        if bytes > self.admitted_bytes {
            self.memory.grow(bytes - self.admitted_bytes)?;
            self.admitted_bytes = bytes;
        }
        Ok(())
    }

    pub(crate) fn retain(&mut self, bytes: usize) {
        assert!(
            bytes <= self.admitted_bytes,
            "retained memory exceeds its lease"
        );
        self.retained_bytes = self
            .retained_bytes
            .checked_add(bytes)
            .expect("admitted memory sum");
    }

    pub(crate) fn retain_existing(&mut self, bytes: usize) -> Result<(), QueryError> {
        let retained_bytes = self.retained_bytes.checked_add(bytes).ok_or_else(|| {
            QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(
                "retained expression memory size overflow".into(),
            ))
        })?;
        if retained_bytes > self.memory.bytes() {
            return Err(cassie_runtime::CassieError::ResourceLimit(
                "retained expression output exceeds its admitted memory".into(),
            )
            .into());
        }
        self.retained_bytes = retained_bytes;
        Ok(())
    }
}

impl Drop for EvaluationMemoryScope<'_> {
    fn drop(&mut self) {
        self.memory.0.borrow_mut().shrink_to(self.retained_bytes);
    }
}

/// Whether evaluating `expr` can build the result of a function.
pub(super) fn calls_function(expr: &Expr) -> bool {
    expr.any_descendant_or_self(&mut |expr| matches!(expr, Expr::Function(_)))
}

/// An owner for the function results of `expr`, when it can have any and the
/// statement has a budget.
pub(super) fn result_owner(
    expr: &Expr,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<EvaluationMemory>, QueryError> {
    controls
        .filter(|_| calls_function(expr))
        .map(EvaluationMemory::new)
        .transpose()
}

/// Gives back what the operands of an expression held beyond `held` bytes, once
/// its own result is a value of fixed size.
pub(super) fn release_operands(
    results: Option<&EvaluationMemory>,
    held: usize,
    result: &Result<ScalarValue, QueryError>,
) {
    if let (
        Some(results),
        Ok(ScalarValue::Null | ScalarValue::Bool(_) | ScalarValue::Int(_) | ScalarValue::Float(_)),
    ) = (results, result)
    {
        results.shrink_to(held);
    }
}

/// Admit copied scalar leaves before allocation. The owner spans the complete
/// expression, including nested function arguments and enclosing pattern work.
pub(super) fn admit_leaf<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    context: EvalContext<'_>,
) -> Result<(), QueryError> {
    let Some(memory) = context.memory else {
        return Ok(());
    };
    if let Some(controls) = context.controls {
        controls.check_interruption()?;
    }
    let bytes = match expr {
        Expr::StringLiteral(text) => text.len(),
        Expr::NumericLiteral(text) => cassie_runtime::memory::retained::numeric_input_bytes(text)?,
        Expr::Column(name) => super::column_value_ref(row, name, context.local_args)
            .map(super::cast_admission::value_workspace_bytes)
            .transpose()?
            .unwrap_or(0),
        Expr::Param(index) => context
            .params
            .get(*index)
            .map(super::cast_admission::value_workspace_bytes)
            .transpose()?
            .unwrap_or(0),
        _ => 0,
    };
    memory.grow(cassie_runtime::memory::retained::mul(bytes, 4)?)
}

pub(crate) struct ProjectionValueContext<'a> {
    pub(crate) params: &'a [Value],
    pub(crate) search: Option<&'a SearchContext>,
    pub(crate) functions: &'a HashMap<String, FunctionMeta>,
    pub(crate) session: Option<&'a CassieSession>,
    pub(crate) resolver: Option<&'a super::ExistsResolver<'a>>,
}

pub(crate) fn evaluate_projection_value_with_owners<R: RowAccess + ?Sized>(
    row: &R,
    expression: &Expr,
    context: &ProjectionValueContext<'_>,
    controls: &QueryExecutionControls,
    memory: Option<&EvaluationMemory>,
    deletion_memory: Option<&EvaluationMemory>,
) -> Result<Value, QueryError> {
    if matches!(expression, Expr::Column(_)) {
        // Reading a column takes no time of its own; the loop over the rows
        // checks the deadline.
        controls.check_canceled()?;
    } else {
        controls.check_interruption()?;
    }
    let results = if memory.is_none() {
        result_owner(expression, Some(controls))?
    } else {
        None
    };
    evaluate_expr_value_with_context(
        row,
        expression,
        EvalContext {
            params: context.params,
            search_context: context.search,
            user_functions: context.functions,
            local_args: None,
            session: context.session,
            exists: context.resolver,
            controls: Some(controls),
            memory,
            deletion_memory,
            results: results.as_ref(),
        },
    )
}

pub(crate) fn evaluate_source_argument<R: RowAccess + ?Sized>(
    row: &R,
    expression: &Expr,
    params: &[Value],
    functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
    memory: &EvaluationMemory,
) -> Result<Value, QueryError> {
    evaluate_source_argument_with_memory(
        row,
        expression,
        params,
        functions,
        session,
        Some(controls),
        memory,
    )
}

pub(crate) fn evaluate_source_argument_with_memory<R: RowAccess + ?Sized>(
    row: &R,
    expression: &Expr,
    params: &[Value],
    functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: Option<&QueryExecutionControls>,
    memory: &EvaluationMemory,
) -> Result<Value, QueryError> {
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    super::evaluate_expr_value_with_context(
        row,
        expression,
        EvalContext {
            params,
            search_context: None,
            user_functions: functions,
            local_args: None,
            session,
            exists: None,
            controls,
            memory: Some(memory),
            deletion_memory: Some(memory),
            results: None,
        },
    )
}

pub(crate) fn evaluate_source_argument_resolving<R: RowAccess + ?Sized>(
    row: &R,
    expression: &Expr,
    context: super::ExistsValueContext<'_>,
    controls: &QueryExecutionControls,
    memory: &EvaluationMemory,
) -> Result<Value, QueryError> {
    controls.check_interruption()?;
    super::evaluate_expr_value_with_context(
        row,
        expression,
        EvalContext {
            params: context.params,
            search_context: context.search,
            user_functions: context.functions,
            local_args: None,
            session: context.session,
            exists: Some(context.resolver),
            controls: Some(controls),
            memory: Some(memory),
            deletion_memory: Some(memory),
            results: None,
        },
    )
}

pub(crate) fn evaluate_expr_value<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    local_args: Option<&HashMap<String, Value>>,
) -> Result<Value, QueryError> {
    let results = result_owner(
        expr,
        session.and_then(CassieSession::statement_execution_controls),
    )?;
    evaluate_expr_value_with_context(
        row,
        expr,
        EvalContext {
            params,
            search_context,
            user_functions,
            local_args,
            session,
            exists: None,
            controls: None,
            memory: None,
            deletion_memory: None,
            results: results.as_ref(),
        },
    )
}

pub(crate) fn eval_scalar<R: RowAccess + ?Sized>(
    row: &R,
    expr: &Expr,
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    local_args: Option<&HashMap<String, Value>>,
    session: Option<&CassieSession>,
) -> Result<ScalarValue, QueryError> {
    let results = result_owner(
        expr,
        session.and_then(CassieSession::statement_execution_controls),
    )?;
    eval_scalar_with_context(
        row,
        expr,
        EvalContext {
            params,
            search_context,
            user_functions,
            local_args,
            session,
            exists: None,
            controls: None,
            memory: None,
            deletion_memory: None,
            results: results.as_ref(),
        },
    )
}

/// Evaluates a constant of a plan under the controls of its statement, so that
/// what it builds is counted as it is while the statement runs.
pub(crate) fn eval_constant_scalar(
    expr: &Expr,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<ScalarValue, QueryError> {
    let row: Vec<(crate::types::ColumnName, Value)> = Vec::new();
    let results = result_owner(expr, Some(controls))?;
    eval_scalar_with_context(
        &row,
        expr,
        EvalContext {
            params: &[],
            search_context: None,
            user_functions,
            local_args: None,
            session: None,
            exists: None,
            controls: Some(controls),
            memory: None,
            deletion_memory: None,
            results: results.as_ref(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn should_deny_computed_array_arguments_before_retaining_unadmitted_fill_output() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: 16_384,
                ..crate::config::CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let memory = EvaluationMemory::new(&controls).expect("expression owner");
        let expression = crate::sql::parser::parse_expression("array_fill(1, ARRAY[512])")
            .expect("computed array");
        let functions = HashMap::new();
        let row = crate::executor::batch::BatchRow::from_projected_values(Vec::new());

        // Act
        let result =
            evaluate_source_argument(&row, &expression, &[], &functions, None, &controls, &memory);

        // Assert
        assert!(matches!(
            result,
            Err(QueryError::Cassie(
                cassie_runtime::CassieError::ResourceLimit(_)
            ))
        ));
        drop(result);
        drop(memory);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
    #[test]
    fn should_admit_reached_concatenation_leaves_before_copies() {
        // Arrange
        let limits = crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 0,
            ..Default::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
        let memory = EvaluationMemory::new(&controls).expect("empty owner");
        let row = crate::executor::batch::BatchRow::new(vec![(
            "input".into(),
            Value::String("bounded".into()),
        )]);
        let expr = crate::sql::parser::parse_expression("input || 'tail'").expect("expression");
        // Act
        let result =
            evaluate_source_argument(&row, &expr, &[], &HashMap::new(), None, &controls, &memory);
        // Assert
        assert!(matches!(
            result,
            Err(QueryError::Cassie(
                cassie_runtime::CassieError::ResourceLimit(_)
            ))
        ));
        drop(result);
        drop(memory);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
    #[test]
    fn should_reject_unadmitted_expanding_casts_before_producing_values() {
        // Arrange
        for (sql, input) in [
            ("CAST(input AS CHAR(512))", "x"),
            ("CAST(input AS JSONB)", "1e2048"),
            ("CAST(input AS NUMERIC)", "1e2_048"),
        ] {
            let controls = QueryExecutionControls::from_limits(
                &crate::config::CassieRuntimeLimits {
                    query_memory_budget_bytes: 1024,
                    ..Default::default()
                },
                Instant::now(),
            );
            let memory = EvaluationMemory::new(&controls).expect("owner");
            let row = crate::executor::batch::BatchRow::new(vec![(
                "input".into(),
                Value::String(input.into()),
            )]);
            let expression = crate::sql::parser::parse_expression(sql).expect("expanding cast");
            // Act
            let result = evaluate_source_argument(
                &row,
                &expression,
                &[],
                &HashMap::new(),
                None,
                &controls,
                &memory,
            );
            // Assert
            assert!(
                matches!(
                    result,
                    Err(QueryError::Cassie(
                        cassie_runtime::CassieError::ResourceLimit(_)
                    ))
                ),
                "{sql}: expected resource denial"
            );
            drop(result);
            drop(memory);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }

    #[test]
    fn should_skip_unreached_expanding_casts() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: 1024,
                ..Default::default()
            },
            Instant::now(),
        );
        let memory = EvaluationMemory::new(&controls).expect("owner");
        let row = crate::executor::batch::BatchRow::from_projected_values(vec![]);
        let expression = crate::sql::parser::parse_expression(
            "CASE WHEN FALSE THEN CAST('x' AS CHAR(512)) ELSE 'ok' END",
        )
        .expect("lazy cast");
        // Act
        let result = evaluate_source_argument(
            &row,
            &expression,
            &[],
            &HashMap::new(),
            None,
            &controls,
            &memory,
        )
        .expect("unreached cast");
        // Assert
        assert_eq!(result, Value::String("ok".into()));
    }
    #[test]
    fn should_admit_escaped_json_text_before_scalar_serialization() {
        // Arrange
        let document = serde_json::Value::String("\0".repeat(100));
        let row = crate::executor::batch::BatchRow::new(vec![(
            "input".into(),
            Value::Json(document.clone()),
        )]);
        let expression = Expr::Cast {
            expr: Box::new(Expr::Column("input".into())),
            data_type: crate::types::DataType::Text,
            source_type: Some(crate::types::DataType::Json),
            identity: crate::sql::ast::CastIdentity::Scalar,
        };
        let baseline = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: 64 * 1024,
                ..Default::default()
            },
            Instant::now(),
        );
        let baseline_memory = EvaluationMemory::new(&baseline).expect("owner");
        let measured = evaluate_source_argument(
            &row,
            &expression,
            &[],
            &HashMap::new(),
            None,
            &baseline,
            &baseline_memory,
        )
        .expect("measure escaped JSON text");
        assert_eq!(
            measured,
            Value::String(serde_json::to_string(&document).expect("JSON text"))
        );
        let peak = baseline.peak_query_memory_bytes();
        assert!(peak > 800);
        drop(measured);
        drop(baseline_memory);
        assert_eq!(baseline.current_query_memory_bytes(), 0);
        for (budget, accepted) in [(800, false), (peak - 1, false), (peak, true)] {
            let controls = QueryExecutionControls::from_limits(
                &crate::config::CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..Default::default()
                },
                Instant::now(),
            );
            let memory = EvaluationMemory::new(&controls).expect("owner");
            // Act
            let result = evaluate_source_argument(
                &row,
                &expression,
                &[],
                &HashMap::new(),
                None,
                &controls,
                &memory,
            );
            // Assert
            if accepted {
                assert_eq!(
                    result.as_ref().expect("admitted JSON text"),
                    &Value::String(serde_json::to_string(&document).expect("JSON text"))
                );
            } else {
                assert!(matches!(
                    &result,
                    Err(QueryError::Cassie(
                        cassie_runtime::CassieError::ResourceLimit(_)
                    ))
                ));
            }
            drop(result);
            drop(memory);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}
