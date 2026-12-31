//! PostgreSQL-style CASE result coercion.
//!
//! When a CASE mixes integer and float results, PostgreSQL resolves the whole
//! expression to `float8`, so an integer branch still yields a float value.
//! The binder makes that explicit by casting integer-typed results to FLOAT,
//! keeping the evaluated values consistent with the declared column type.

use super::{
    infer_expr_type, DataType, Expr, FieldSchema, HashMap, Schema, SelectItem, SelectStatement,
};
use crate::sql::ast::{CteQuery, ParsedStatement, QuerySource, QueryStatement};

pub(crate) fn coerce_parameterized_boolean_case_results(
    statement: &mut ParsedStatement,
    parameter_type_oids: &[i32],
) {
    match &mut statement.statement {
        QueryStatement::Select(select) => {
            visit_select(select, parameter_type_oids);
        }
        QueryStatement::Explain(explain) => {
            coerce_parameterized_boolean_case_results(&mut explain.statement, parameter_type_oids);
        }
        _ => {}
    }
}

fn visit_select(select: &mut SelectStatement, parameter_type_oids: &[i32]) {
    visit_source(&mut select.source, parameter_type_oids);
    for cte in &mut select.ctes {
        match &mut cte.query {
            CteQuery::Simple(statement) => {
                coerce_parameterized_boolean_case_results(statement, parameter_type_oids);
            }
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                coerce_parameterized_boolean_case_results(base, parameter_type_oids);
                coerce_parameterized_boolean_case_results(recursive, parameter_type_oids);
            }
        }
    }
    if let Some(set) = &mut select.set {
        visit_select(&mut set.right, parameter_type_oids);
    }
    for item in &mut select.projection {
        visit_item(item, parameter_type_oids);
    }
    for expression in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.distinct_on)
        .chain(&mut select.group_by)
    {
        visit_expression(expression, parameter_type_oids);
    }
    for order in &mut select.order {
        visit_expression(&mut order.expr, parameter_type_oids);
    }
}

fn visit_item(item: &mut SelectItem, parameter_type_oids: &[i32]) {
    match item {
        SelectItem::Expr { expr, .. } => visit_expression(expr, parameter_type_oids),
        SelectItem::Function { function, .. } => {
            for expression in function.expressions_mut() {
                visit_expression(expression, parameter_type_oids);
            }
        }
        SelectItem::WindowFunction { function, .. } => {
            for expression in function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
                .chain(&mut function.partition_by)
            {
                visit_expression(expression, parameter_type_oids);
            }
            for order in &mut function.order_by {
                visit_expression(&mut order.expr, parameter_type_oids);
            }
        }
        SelectItem::Wildcard | SelectItem::Column { .. } => {}
    }
}

fn visit_source(source: &mut QuerySource, parameter_type_oids: &[i32]) {
    match source {
        QuerySource::Values { rows } => {
            for expression in rows.iter_mut().flatten() {
                visit_expression(expression, parameter_type_oids);
            }
        }
        QuerySource::Aliased { source, .. } => visit_source(source, parameter_type_oids),
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            visit_source(source, parameter_type_oids);
            visit_expression(rate, parameter_type_oids);
            if let Some(seed) = repeatable {
                visit_expression(seed, parameter_type_oids);
            }
        }
        QuerySource::Subquery { select, .. } => visit_select(select, parameter_type_oids),
        QuerySource::Join {
            left, right, on, ..
        } => {
            visit_source(left, parameter_type_oids);
            visit_source(right, parameter_type_oids);
            visit_expression(on, parameter_type_oids);
        }
        QuerySource::TableFunction { function, .. } => {
            for expression in function.expressions_mut() {
                visit_expression(expression, parameter_type_oids);
            }
        }
        QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => {}
    }
}

fn visit_expression(expression: &mut Expr, parameter_type_oids: &[i32]) {
    match expression {
        Expr::Exists(statement) => {
            coerce_parameterized_boolean_case_results(statement, parameter_type_oids);
        }
        Expr::Subquery(subquery) => {
            for operand in subquery.operands_mut() {
                visit_expression(operand, parameter_type_oids);
            }
            coerce_parameterized_boolean_case_results(&mut subquery.query, parameter_type_oids);
        }
        _ => {
            let _ = expression.try_visit_children_mut(|child| {
                visit_expression(child, parameter_type_oids);
                Ok::<(), std::convert::Infallible>(())
            });
        }
    }
    let Expr::Case {
        branches,
        else_expr,
        ..
    } = expression
    else {
        return;
    };
    let parameter_is_boolean = branches
        .iter()
        .map(|(_, result)| result)
        .chain(else_expr.as_deref())
        .any(|result| {
            matches!(result, Expr::Param(index) if parameter_type_oids.get(*index) == Some(&16))
        });
    if !parameter_is_boolean {
        return;
    }
    let coerce = |result: &mut Expr| {
        if let Expr::StringLiteral(input) = result {
            if let Some(value) = crate::types::boolean::parse_text(input) {
                *result = Expr::BoolLiteral(value);
            }
        }
    };
    for (_, result) in branches {
        coerce(result);
    }
    if let Some(result) = else_expr {
        coerce(result);
    }
}

pub(super) fn unify_select_case_results(
    select: &mut SelectStatement,
    field_types: &crate::sql::FieldTypeMap,
) {
    let schema = Schema {
        fields: field_types
            .iter()
            .map(|(name, data_type)| FieldSchema {
                name: name.clone(),
                data_type: data_type.clone(),
                nullable: true,
            })
            .collect(),
    };
    let type_of = |expr: &Expr| infer_expr_type(expr, &schema, &HashMap::new(), &[]);
    let unify = |expr: &mut Expr| *expr = unify_case_results(expr, &type_of);
    for item in &mut select.projection {
        match item {
            SelectItem::Expr { expr, .. } => unify(expr),
            SelectItem::Function { function, .. } => function.expressions_mut().for_each(unify),
            SelectItem::WindowFunction { function, .. } => {
                function.args.iter_mut().for_each(unify);
                function.filter.iter_mut().for_each(|filter| unify(filter));
                function.partition_by.iter_mut().for_each(unify);
                function
                    .order_by
                    .iter_mut()
                    .for_each(|order| unify(&mut order.expr));
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
    select.filter.iter_mut().for_each(unify);
    select.having.iter_mut().for_each(unify);
    select.group_by.iter_mut().for_each(unify);
    select
        .order
        .iter_mut()
        .for_each(|order| unify(&mut order.expr));
}

/// Applies `change` to every result of a `CASE`.
fn map_results(case: &Expr, change: impl Fn(&Expr) -> Expr) -> Expr {
    let Expr::Case {
        operand,
        branches,
        else_expr,
    } = case
    else {
        return case.clone();
    };
    Expr::Case {
        operand: operand.clone(),
        branches: branches
            .iter()
            .map(|(when, then)| (when.clone(), change(then)))
            .collect(),
        else_expr: else_expr.as_deref().map(|result| Box::new(change(result))),
    }
}

/// Converts the results of every CASE in `expr` to their common type.
pub(super) fn unify_case_results(expr: &Expr, type_of: &dyn Fn(&Expr) -> Option<DataType>) -> Expr {
    let expr = expr.map_children(|child| unify_case_results(child, type_of));
    let Expr::Case {
        branches,
        else_expr,
        ..
    } = &expr
    else {
        return expr;
    };
    let result_type = |result: &Expr| {
        if matches!(result, Expr::StringLiteral(_)) {
            Some(DataType::Null)
        } else {
            type_of(result)
        }
    };
    // The value of ELSE comes first, as in PostgreSQL.
    let results = || {
        else_expr
            .as_deref()
            .into_iter()
            .chain(branches.iter().map(|(_, then)| then))
    };
    let has_boolean = results().any(|result| result_type(result) == Some(DataType::Boolean));
    if has_boolean {
        return map_results(&expr, |result| match result {
            Expr::StringLiteral(input) => crate::types::boolean::parse_text(input)
                .map_or_else(|| result.clone(), Expr::BoolLiteral),
            _ => result.clone(),
        });
    }
    let mut common = DataType::Null;
    for result in results() {
        let Some(data_type) = result_type(result) else {
            return expr;
        };
        let Some(next) = cassie_binder::conditional::common_case_type(common, data_type) else {
            return expr;
        };
        common = next;
    }
    let has_float = common == DataType::Float;
    let has_integer =
        results().any(|result| result_type(result).is_some_and(|data_type| is_integer(&data_type)));
    let has_numeric = results().any(|result| {
        matches!(
            result_type(result),
            Some(DataType::Extended(
                crate::types::extended::ExtendedType::Numeric(_)
            ))
        )
    });
    let has_real = common == DataType::Extended(crate::types::extended::ExtendedType::Real);
    // An integer branch beside a `numeric` or `real` one yields such values.
    let numeric = (has_numeric || has_real) && has_integer && !has_float;
    let exact = if has_real {
        common.clone()
    } else {
        DataType::Extended(crate::types::extended::ExtendedType::Numeric(None))
    };
    if !(numeric || has_float && has_integer) {
        if common == DataType::Null
            || !results().any(|result| result_type(result) == Some(DataType::Null))
        {
            return expr;
        }
        // The literal keeps its length: `varchar` is common to every `varchar(n)`.
        if matches!(common, DataType::Varchar { .. }) {
            common = DataType::Varchar { length: None };
        }
        return map_results(&expr, |result| {
            if !matches!(result, Expr::StringLiteral(_)) {
                return result.clone();
            }
            Expr::Cast {
                // An unknown literal is input to the selected common type.
                // Validate it at binding even when this branch is unreachable.
                expr: Box::new(result.clone()),
                data_type: common.clone(),
                source_type: Some(DataType::Text),
                identity: crate::sql::ast::CastIdentity::Scalar,
            }
        });
    }
    map_results(&expr, |result| {
        if !result_type(result).is_some_and(|data_type| is_integer(&data_type)) {
            result.clone()
        } else if numeric {
            Expr::Cast {
                expr: Box::new(result.clone()),
                data_type: exact.clone(),
                source_type: None,
                identity: crate::sql::ast::CastIdentity::Scalar,
            }
        } else {
            cassie_binder::conditional::float_carrier(result.clone())
        }
    })
}

fn is_integer(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt
    )
}
