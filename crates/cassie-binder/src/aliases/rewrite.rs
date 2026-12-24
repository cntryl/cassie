use super::{is_relation_row, resolve_reference_with_outer, AliasResolutionError, Namespace};
use cassie_sql::ast::{
    Expr, FunctionCall, ParsedStatement, RowComparison, RowComparisonOp, NAMED_ROW_FUNCTION,
};
use cassie_sql::column_identifier::ColumnIdentifierPath;
use cassie_sql::projection_slot;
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
        if is_relation_row(name, namespaces, outer_fields) {
            *expr = named_row(name, namespaces, outer_fields, single, is_projection_slot)
                .map_err(convert_error)?;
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
        let rows = |side: &Expr<A>| match side {
            Expr::Column(name) if is_relation_row(name, namespaces, outer_fields) => {
                relation_row_fields(name, namespaces, single, outer_fields, is_projection_slot)
                    .map(|fields| fields.map(values_of))
            }
            _ => Ok(None),
        };
        // Whole rows compare as values, in which a NULL field equals a NULL
        // one. A derived row that an outer join may not find has no such
        // value, so it compares column by column.
        let has_no_value = |side: &Expr<A>| {
            matches!(side, Expr::Column(name) if namespaces.iter().any(|namespace| {
                namespace.nullable && !namespace.reserved_identity && namespace.is_called(name)
            }))
        };
        if RowComparisonOp::from_binary(op).is_some() && (has_no_value(left) || has_no_value(right))
        {
            if let (Some(left_fields), Some(right_fields)) = (
                rows(left).map_err(convert_error)?,
                rows(right).map_err(convert_error)?,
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

/// The name and value of each column of a relation's row.
type RowFields<A> = Vec<(String, Expr<A>)>;

/// The columns of the relation `name` and their values.
fn relation_row_fields<A>(
    name: &str,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
    is_projection_slot: &impl Fn(&str) -> bool,
) -> Result<Option<RowFields<A>>, AliasResolutionError> {
    let Some(namespace) = namespaces
        .iter()
        .find(|namespace| namespace.is_called(name))
    else {
        return Ok(None);
    };
    let fields = &namespace.fields;
    let named = |physical: &str, until: usize| {
        let same = |(_, other): &&(String, String)| other == physical;
        fields[..until].iter().filter(same).count()
    };
    let is_identity = |index: usize| namespace.identities.contains(&index);
    let has_declared_id = fields
        .iter()
        .enumerate()
        .any(|(index, (visible, physical))| {
            visible == "id" && physical != "_id" && !is_identity(index)
        });
    fields
        .iter()
        .enumerate()
        // The identity of a table without an `id` is no column of its row, also
        // after the `*` of a derived table has passed it on as `id`.
        .filter(|(index, (visible, physical))| {
            let held_as_identity =
                physical == "_id" && (namespace.reserved_identity || visible == "id");
            let passed_on = has_declared_id && visible == "id" && is_identity(*index);
            !(held_as_identity || passed_on)
        })
        .map(|(index, (visible, physical))| {
            let column = || {
                if single {
                    physical.clone()
                } else {
                    format!("{}.{physical}", namespace.qualifier)
                }
            };
            // A name that repeats in a derived table finds only one of its
            // columns, so each of them goes by its position.
            if named(physical, fields.len()) > 1 {
                let slot = projection_slot::encode(&column(), named(physical, index));
                return Ok((visible.clone(), Expr::Column(slot)));
            }
            // A visible name that repeats, as unlisted columns beside a list
            // may, finds no single column, so each is read where it is held.
            if fields.iter().filter(|(other, _)| other == visible).count() > 1 {
                return Ok((visible.clone(), Expr::Column(column())));
            }
            let qualified = format!("{}.{visible}", namespace.name);
            let field = if is_projection_slot(&qualified) {
                qualified
            } else {
                resolve_reference_with_outer(&qualified, namespaces, single, outer_fields)?
            };
            Ok((visible.clone(), Expr::Column(field)))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn values_of<A>(fields: RowFields<A>) -> Vec<Expr<A>> {
    fields.into_iter().map(|(_, value)| value).collect()
}

/// The row of the relation `name`, which is `NULL` where an outer join found
/// no row of it.
fn named_row<A>(
    name: &str,
    namespaces: &[Namespace],
    outer_fields: &HashSet<String, impl BuildHasher>,
    single: bool,
    is_projection_slot: &impl Fn(&str) -> bool,
) -> Result<Expr<A>, AliasResolutionError> {
    let fields = relation_row_fields(name, namespaces, single, outer_fields, is_projection_slot)?
        .unwrap_or_default();
    let row = Expr::Function(Box::new(FunctionCall {
        name: NAMED_ROW_FUNCTION.into(),
        args: fields
            .into_iter()
            .flat_map(|(name, value)| {
                let path = ColumnIdentifierPath::parse(&name);
                let name = path.map_or(name, |path| path.declared_name());
                [Expr::StringLiteral(name), value]
            })
            .collect(),
        ..FunctionCall::default()
    }));
    let Some(namespace) = namespaces
        .iter()
        .find(|namespace| namespace.nullable && namespace.is_called(name))
    else {
        return Ok(row);
    };
    if !namespace.reserved_identity {
        return Err(AliasResolutionError::Unsupported(format!(
            "the whole row of '{name}' is not supported where an outer join may find no row of it"
        )));
    }
    let identity = resolve_reference_with_outer(
        &format!("{}._id", namespace.name),
        namespaces,
        single,
        outer_fields,
    )?;
    Ok(Expr::Case {
        operand: None,
        branches: vec![(
            Expr::IsNull {
                expr: Box::new(Expr::Column(identity)),
                negated: true,
            },
            row,
        )],
        else_expr: None,
    })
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
                let row_fields = relation_row_fields(
                    relation,
                    namespaces,
                    single,
                    outer_fields,
                    is_projection_slot,
                );
                let Some(row_fields) = row_fields.map_err(convert_error)? else {
                    return Err(convert_error(AliasResolutionError::Planner(format!(
                        "unknown relation qualifier '{relation}'"
                    ))));
                };
                expanded.extend(values_of(row_fields));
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
