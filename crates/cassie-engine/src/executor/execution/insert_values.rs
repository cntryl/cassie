//! Materialize scalar VALUES before starting the insertion loop.
use super::{
    check_timeout, filter, insert_expr_to_value, Cassie, CassieSession, Expr, FunctionMeta,
    HashMap, QueryError, Value,
};
use crate::types::ColumnName;
use cassie_mutations::InsertValue;
use cassie_runtime::controls::QueryExecutionControls;

pub(super) struct ValuesContext<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) params: &'a [Value],
    pub(super) functions: &'a HashMap<String, FunctionMeta>,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) controls: &'a QueryExecutionControls,
}

pub(super) fn evaluate(
    rows: &[Vec<Expr>],
    context: &ValuesContext<'_>,
) -> Result<Vec<Vec<InsertValue>>, QueryError> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|expression| {
                    if expression.is_default_assignment() {
                        Ok(InsertValue::Default)
                    } else if matches!(expression, Expr::StringLiteral(_)) {
                        value(expression, context).map(InsertValue::UnknownLiteral)
                    } else {
                        value(expression, context).map(InsertValue::Value)
                    }
                })
                .collect()
        })
        .collect()
}

fn value(expression: &Expr, context: &ValuesContext<'_>) -> Result<Value, QueryError> {
    check_timeout(context.controls)?;
    if matches!(
        expression,
        Expr::StringLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::IntegerLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::Null
            | Expr::Param(_)
    ) {
        return insert_expr_to_value(expression, context.params).map_err(QueryError::General);
    }
    if expression.any_descendant_or_self(&mut |child| {
        matches!(child, Expr::Function(function) if crate::sql::functions::is_aggregate_function(&function.name))
    }) {
        return Err(QueryError::Cassie(cassie_runtime::CassieError::Execution(
            "aggregate functions are not allowed in VALUES".into(),
        )));
    }
    if expression.any_descendant_or_self(&mut |child| matches!(child, Expr::Column(_))) {
        return Err(QueryError::General(
            "INSERT VALUES scalar expressions cannot reference columns".into(),
        ));
    }
    if super::super::dml_table_routines::runs_subqueries(expression, context.functions) {
        return subquery_value(expression, context);
    }
    filter::evaluate_expr_value(
        &Vec::<(ColumnName, Value)>::new(),
        expression,
        context.params,
        None,
        context.functions,
        context.session,
        None,
    )
}

/// The value of an expression that runs a subquery, which reads the data as it
/// was when the statement began.
fn subquery_value(expression: &Expr, context: &ValuesContext<'_>) -> Result<Value, QueryError> {
    let controls = crate::executor::execution::entrypoints::statement_read_controls(
        context.cassie,
        context.session,
        context.controls,
    )?;
    let (_read, _overlay) =
        crate::executor::execution::entrypoints::enter_statement_read(&controls);
    let expression = crate::executor::execution::resolve_statement_exists(
        context.cassie,
        context.session,
        expression,
        context.functions,
        context.params,
        &controls,
    )?;
    // What is left is in the bodies of the functions that it calls.
    let ctes = crate::executor::execution::CteContext::new();
    let resolution = crate::executor::execution::ExistsResolutionContext {
        cassie: context.cassie,
        session: context.session,
        binding_context: None,
        cte_context: &ctes,
        user_functions: context.functions,
        params: context.params,
        parameter_type_oids: &[],
        controls: &controls,
        outer_row: None,
        subqueries: None,
    };
    let resolve = |expr: &Expr, local_args: Option<&HashMap<String, Value>>| {
        crate::executor::execution::resolve_exists_expr_with_local_args(
            &resolution,
            expr,
            local_args,
        )
    };
    filter::evaluate_resolving_exists(
        &Vec::<(ColumnName, Value)>::new(),
        &expression,
        filter::ExistsValueContext {
            params: context.params,
            search: None,
            functions: context.functions,
            session: context.session,
            resolver: &resolve,
        },
    )
}
