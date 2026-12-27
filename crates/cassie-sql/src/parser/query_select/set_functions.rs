//! Set-returning functions in a select list, moved to the FROM clause.

use super::{Expr, QuerySource, SqlError};
use crate::ast::{JoinKind, SelectItem};

pub(super) fn lift_select_set_functions(
    projection: &mut [SelectItem],
    order: &mut [super::OrderExpr],
    source: &mut QuerySource,
) -> Result<(), SqlError> {
    if order.is_empty() && is_object_keys_alone(projection) {
        return Ok(());
    }
    let mut calls = Vec::new();
    let mut labels = Vec::new();
    for item in projection {
        let root_output = match item {
            SelectItem::Function { function, alias }
                if crate::registry::table_sources::is_generated(&function.name) =>
            {
                Some(alias.clone().unwrap_or_else(|| {
                    function
                        .name
                        .rsplit('.')
                        .next()
                        .unwrap_or(&function.name)
                        .to_owned()
                }))
            }
            _ => None,
        };
        let expression = match item {
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::Expr { expr, .. } => expr.clone(),
            _ => continue,
        };
        let mut expression = expression;
        lift_set_functions_in_expr(&mut expression, &mut calls, &mut labels)?;
        match item {
            SelectItem::Function { function, alias } => {
                if let Expr::Function(changed) = expression {
                    *function = *changed;
                } else {
                    *item = SelectItem::Expr {
                        expr: expression,
                        alias: alias.take().or(root_output),
                    };
                }
            }
            SelectItem::Expr { expr, .. } => *expr = expression,
            _ => unreachable!("selected expression item"),
        }
    }
    // An ORDER BY key that is a selected call sorts by its column.
    for key in order {
        lift_selected_calls(&mut key.expr, &calls, &labels);
    }
    if calls.is_empty() {
        return Ok(());
    }
    let generated = QuerySource::Aliased {
        source: Box::new(QuerySource::TableFunction {
            name: crate::ast::SELECT_SET_FUNCTIONS.to_owned(),
            function: crate::ast::FunctionCall {
                name: crate::ast::SELECT_SET_FUNCTIONS.to_owned(),
                args: calls,
                ..crate::ast::FunctionCall::default()
            },
            lateral: true,
            with_ordinality: false,
            form: None,
        }),
        alias: "__select_srf".to_owned(),
        column_aliases: labels,
    };
    *source = if matches!(source, QuerySource::SingleRow) {
        generated
    } else {
        QuerySource::Join {
            left: Box::new(std::mem::replace(source, QuerySource::SingleRow)),
            right: Box::new(generated),
            kind: JoinKind::Cross,
            on: Expr::BoolLiteral(true),
            using: Box::default(),
        }
    };
    Ok(())
}

/// Whether the select list is one call for the keys of an object. The projection
/// expands its rows itself, within the memory of the query.
fn is_object_keys_alone(projection: &[SelectItem]) -> bool {
    let [SelectItem::Function { function, .. }] = projection else {
        return false;
    };
    crate::registry::table_sources::is_bare_object_keys(&function.name)
        && !function
            .args
            .iter()
            .any(|argument| argument.any_descendant_or_self(&mut is_select_set_function))
}

fn is_select_set_function(expression: &Expr) -> bool {
    matches!(expression, Expr::Function(function)
        if crate::registry::table_sources::is_generated(&function.name)
            && !function
                .name
                .eq_ignore_ascii_case(crate::ast::SELECT_SET_FUNCTIONS))
}

fn lift_selected_calls(expression: &mut Expr, calls: &[Expr], labels: &[String]) {
    if is_select_set_function(expression) {
        // Positions are no part of the tree, so equal calls print alike.
        let wanted = format!("{expression:?}");
        let selected = |call: &Expr| format!("{call:?}") == wanted;
        if let Some(index) = calls.iter().position(selected) {
            *expression = Expr::Column(format!("__select_srf.{}", labels[index]));
        }
        return;
    }
    let _ = expression.try_visit_children_mut::<()>(|child| {
        lift_selected_calls(child, calls, labels);
        Ok(())
    });
}

/// `PostgreSQL` evaluates no set function in `CASE`, `COALESCE` or the argument
/// of an aggregate.
fn reject_set_function_context(expression: &Expr) -> Result<(), SqlError> {
    let context = match expression {
        Expr::Case { .. } => "set-returning functions are not allowed in CASE",
        Expr::Function(function) if function.name.eq_ignore_ascii_case("coalesce") => {
            "set-returning functions are not allowed in COALESCE"
        }
        Expr::Function(function)
            if crate::registry::functions::is_aggregate_function(&function.name) =>
        {
            "aggregate function calls cannot contain set-returning function calls"
        }
        _ => return Ok(()),
    };
    if expression.any_descendant_or_self(&mut is_select_set_function) {
        return Err(SqlError::diagnostic("0A000", context.to_owned()));
    }
    Ok(())
}

fn lift_set_functions_in_expr(
    expression: &mut Expr,
    calls: &mut Vec<Expr>,
    labels: &mut Vec<String>,
) -> Result<(), SqlError> {
    reject_set_function_context(expression)?;
    if let Expr::Function(function) = expression {
        if crate::registry::table_sources::is_generated(&function.name)
            && !function
                .name
                .eq_ignore_ascii_case(crate::ast::SELECT_SET_FUNCTIONS)
        {
            if set_function_output_columns(function) > 1 {
                return Err(SqlError::diagnostic(
                    "0A000",
                    format!(
                        "multi-column set-returning function {} cannot stand in a SELECT expression",
                        function.name
                    ),
                ));
            }
            let column = format!("srf_{}", calls.len() + 1);
            let mut call = (**function).clone();
            crate::registry::table_sources::expand_splitter(&mut call);
            calls.push(Expr::Function(Box::new(call)));
            labels.push(column.clone());
            *expression = Expr::Column(format!("__select_srf.{column}"));
            return Ok(());
        }
    }
    let mut failure = None;
    let _ = expression.try_visit_children_mut::<()>(|child| {
        if failure.is_none() {
            failure = lift_set_functions_in_expr(child, calls, labels).err();
        }
        Ok(())
    });
    failure.map_or(Ok(()), Err)
}

fn set_function_output_columns(function: &crate::ast::FunctionCall) -> usize {
    if crate::registry::table_sources::json_element_source(&function.name)
        .is_some_and(|source| source.each)
    {
        return 2;
    }
    if crate::registry::table_sources::record_source(&function.name).is_some() {
        return 2;
    }
    if crate::registry::table_sources::is_unnest(&function.name) {
        return function.args.len().max(1);
    }
    1
}
