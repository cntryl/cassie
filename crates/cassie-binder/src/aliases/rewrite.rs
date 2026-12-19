use super::{resolve_reference_with_outer, AliasResolutionError, Namespace};
use cassie_sql::ast::{Expr, FunctionCall, ParsedStatement, RowComparison, RowComparisonOp};
use std::collections::HashSet;
use std::hash::BuildHasher;

/// Rewrites row and column references while leaving nested-query ownership to the caller.
///
/// The callback keeps statement-scope traversal in the engine, where concrete source
/// discovery and error translation remain available. The expression attachment stays
/// generic so the syntax AST and the engine's attached AST share the same rewrite.
///
/// # Errors
///
/// Returns a translated alias-resolution error or an error produced by the nested-query
/// callback.
pub fn rewrite_expression<A, E, IsProjectionSlot, RewriteNested, ConvertError>(
    expr: &mut Expr<A>,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
    is_projection_slot: &IsProjectionSlot,
    rewrite_nested: &mut RewriteNested,
    convert_error: &ConvertError,
) -> Result<(), E>
where
    A: Clone,
    IsProjectionSlot: Fn(&str) -> bool,
    RewriteNested: FnMut(&mut ParsedStatement<A>, &[Namespace]) -> Result<(), E>,
    ConvertError: Fn(AliasResolutionError) -> E,
{
    if let Expr::Exists(statement) = expr {
        rewrite_nested(statement, namespaces)?;
        return Ok(());
    }
    if let Expr::Subquery(subquery) = expr {
        rewrite_nested(&mut subquery.query, namespaces)?;
    }
    if let Expr::Column(name) = expr {
        if let Some(fields) = relation_row_fields(
            name,
            namespaces,
            single,
            outer_fields,
            is_projection_slot,
            convert_error,
        )? {
            *expr = Expr::Function(Box::new(FunctionCall::<A> {
                name: "row".into(),
                args: fields,
                ..FunctionCall::default()
            }));
            return Ok(());
        }
        if is_projection_slot(name) {
            return Ok(());
        }
        *name = resolve_reference_with_outer(name, namespaces, single, outer_fields)
            .map_err(convert_error)?;
        return Ok(());
    }
    if let Expr::RowCompare(comparison) = expr {
        expand_row_fields(
            &mut comparison.left,
            namespaces,
            single,
            outer_fields,
            is_projection_slot,
            rewrite_nested,
            convert_error,
        )?;
        expand_row_fields(
            &mut comparison.right,
            namespaces,
            single,
            outer_fields,
            is_projection_slot,
            rewrite_nested,
            convert_error,
        )?;
        return Ok(());
    }
    if let Expr::Binary { left, op, right } = expr {
        if let (Expr::Column(left_name), Expr::Column(right_name)) = (left.as_ref(), right.as_ref())
        {
            if let (Some(left_fields), Some(right_fields)) = (
                relation_row_fields(
                    left_name,
                    namespaces,
                    single,
                    outer_fields,
                    is_projection_slot,
                    convert_error,
                )?,
                relation_row_fields(
                    right_name,
                    namespaces,
                    single,
                    outer_fields,
                    is_projection_slot,
                    convert_error,
                )?,
            ) {
                if let Some(op) = RowComparisonOp::from_binary(op) {
                    *expr = Expr::RowCompare(Box::new(RowComparison::<A> {
                        left: left_fields,
                        op,
                        right: right_fields,
                    }));
                    return Ok(());
                }
            }
        }
    }
    let mut failure = None;
    *expr = expr.map_children(|child| {
        let mut child = child.clone();
        if let Err(error) = rewrite_expression(
            &mut child,
            namespaces,
            single,
            outer_fields,
            is_projection_slot,
            rewrite_nested,
            convert_error,
        ) {
            failure = Some(error);
        }
        child
    });
    failure.map_or(Ok(()), Err)
}

fn relation_row_fields<A, E, IsProjectionSlot, ConvertError>(
    name: &str,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
    is_projection_slot: &IsProjectionSlot,
    convert_error: &ConvertError,
) -> Result<Option<Vec<Expr<A>>>, E>
where
    IsProjectionSlot: Fn(&str) -> bool,
    ConvertError: Fn(AliasResolutionError) -> E,
{
    let Some(namespace) = namespaces
        .iter()
        .find(|namespace| namespace.name == name || namespace.qualifier == name)
    else {
        return Ok(None);
    };
    let fields = namespace
        .fields
        .iter()
        .map(|(visible, _)| {
            let qualified = format!("{}.{visible}", namespace.name);
            let field = if is_projection_slot(&qualified) {
                qualified
            } else {
                resolve_reference_with_outer(&qualified, namespaces, single, outer_fields)
                    .map_err(convert_error)?
            };
            Ok(Expr::Column(field))
        })
        .collect::<Result<Vec<_>, E>>()?;
    Ok(Some(fields))
}

fn expand_row_fields<A, E, IsProjectionSlot, RewriteNested, ConvertError>(
    fields: &mut Vec<Expr<A>>,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
    is_projection_slot: &IsProjectionSlot,
    rewrite_nested: &mut RewriteNested,
    convert_error: &ConvertError,
) -> Result<(), E>
where
    A: Clone,
    IsProjectionSlot: Fn(&str) -> bool,
    RewriteNested: FnMut(&mut ParsedStatement<A>, &[Namespace]) -> Result<(), E>,
    ConvertError: Fn(AliasResolutionError) -> E,
{
    let mut expanded = Vec::with_capacity(fields.len());
    for field in fields.drain(..) {
        if let Expr::Column(name) = &field {
            if let Some(relation) = name.strip_suffix(".*") {
                let Some(row_fields) = relation_row_fields(
                    relation,
                    namespaces,
                    single,
                    outer_fields,
                    is_projection_slot,
                    convert_error,
                )?
                else {
                    return Err(convert_error(AliasResolutionError::Planner(format!(
                        "unknown relation qualifier '{relation}'"
                    ))));
                };
                expanded.extend(row_fields);
                continue;
            }
        }
        let mut field = field;
        rewrite_expression(
            &mut field,
            namespaces,
            single,
            outer_fields,
            is_projection_slot,
            rewrite_nested,
            convert_error,
        )?;
        expanded.push(field);
    }
    *fields = expanded;
    Ok(())
}
