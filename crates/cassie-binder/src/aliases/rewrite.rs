use super::{
    is_relation_row, relation_star, resolve_reference_with_outer, AliasResolutionError, Namespace,
    NamespaceKind,
};
use cassie_sql::ast::{
    BinaryOp, Expr, FunctionCall, ParsedStatement, RowComparison, RowComparisonOp,
    NAMED_ROW_FUNCTION,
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
        // `relation.*` as an argument is the row of the relation.
        if let Some(relation) = relation_star(name, namespaces) {
            *expr = named_row(
                relation,
                namespaces,
                outer_fields,
                single,
                is_projection_slot,
            )
            .map_err(convert_error)?;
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
        // Whole rows compare as values, in which a NULL field equals a NULL
        // one. An outer join may find no row of a derived table, which has no
        // identity to tell that by.
        let may_miss =
            |side: &Expr<A>| matches!(side, Expr::Column(name) if may_miss_row(name, namespaces));
        if let Some(comparison) =
            RowComparisonOp::from_binary(op).filter(|_| may_miss(left) || may_miss(right))
        {
            let row_side = |side: &Expr<A>| {
                compared_row(side, namespaces, single, outer_fields, is_projection_slot)
            };
            if let (Some(left_row), Some(right_row)) = (
                row_side(left).map_err(convert_error)?,
                row_side(right).map_err(convert_error)?,
            ) {
                if let Some(compared) =
                    compare_missable_rows(&left_row, (op.clone(), comparison), &right_row)
                {
                    *expr = compared;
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
        // Identity provenance is authoritative: a spelling such as `_id` can
        // also be a real derived output, while a passed physical identity is
        // never a column of the SQL row.
        .filter(|(index, (visible, physical))| {
            let held_as_identity =
                physical == "_id" && (namespace.reserved_identity || visible == "id");
            let passed_on = has_declared_id && visible == "id" && is_identity(*index);
            !(is_identity(*index) || held_as_identity || passed_on)
        })
        .map(|(index, (visible, physical))| {
            // An alias on a stored relation hides its original qualifier
            // without renaming its row type. A derived or WITH relation has
            // no stored row type and uses the names in its alias list.
            let field_name = if namespace.hidden.is_empty() {
                visible
            } else {
                physical
            };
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
                return Ok((field_name.clone(), Expr::Column(slot)));
            }
            // A visible name that repeats, as unlisted columns beside a list
            // may, finds no single column, so each is read where it is held.
            if fields.iter().filter(|(other, _)| other == visible).count() > 1 {
                return Ok((field_name.clone(), Expr::Column(column())));
            }
            let qualified = format!("{}.{visible}", namespace.name);
            let field = if is_projection_slot(&qualified) {
                qualified
            } else {
                resolve_reference_with_outer(&qualified, namespaces, single, outer_fields)?
            };
            Ok((field_name.clone(), Expr::Column(field)))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn values_of<A>(fields: RowFields<A>) -> Vec<Expr<A>> {
    fields.into_iter().map(|(_, value)| value).collect()
}

/// Whether `name` is a derived relation of which an outer join may find no row.
/// Nothing but its columns tells whether one of its rows was found.
#[must_use]
pub fn may_miss_row(name: &str, namespaces: &[Namespace]) -> bool {
    namespaces.iter().any(|namespace| {
        namespace.nullable
            && !namespace.reserved_identity
            && namespace.kind != NamespaceKind::ScalarFunction
            && namespace.is_called(name)
    })
}

/// One side of a comparison of two rows.
struct RowSide<A> {
    fields: RowFields<A>,
    /// The row as one value, unless an outer join may find no row of it.
    value: Option<Expr<A>>,
}

/// The row that `side` names, if it names one.
fn compared_row<A: Clone>(
    side: &Expr<A>,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
    is_projection_slot: &impl Fn(&str) -> bool,
) -> Result<Option<RowSide<A>>, AliasResolutionError> {
    let Expr::Column(name) = side else {
        return Ok(None);
    };
    if !is_relation_row(name, namespaces, outer_fields) {
        return Ok(None);
    }
    let Some(fields) =
        relation_row_fields(name, namespaces, single, outer_fields, is_projection_slot)?
    else {
        return Ok(None);
    };
    let value = if may_miss_row(name, namespaces) {
        None
    } else {
        Some(named_row(
            name,
            namespaces,
            outer_fields,
            single,
            is_projection_slot,
        )?)
    };
    Ok(Some(RowSide { fields, value }))
}

/// Compares two rows of which an outer join may find one or none. A row with a
/// value in some column was found, and found rows compare as values. Otherwise
/// they compare column by column, which gives what a missing row gives.
fn compare_missable_rows<A: Clone>(
    left: &RowSide<A>,
    (op, comparison): (BinaryOp, RowComparisonOp),
    right: &RowSide<A>,
) -> Option<Expr<A>> {
    let missable = [left, right]
        .into_iter()
        .filter(|side| side.value.is_none());
    let found = joined(
        &BinaryOp::And,
        missable
            .clone()
            .filter_map(|side| joined(&BinaryOp::Or, null_tests(&side.fields, true))),
    )?;
    let missing = joined(
        &BinaryOp::Or,
        missable.filter_map(|side| joined(&BinaryOp::And, null_tests(&side.fields, false))),
    )?;
    let value = |side: &RowSide<A>| {
        side.value
            .clone()
            .unwrap_or_else(|| row_value(side.fields.clone()))
    };
    let as_values = binary(value(left), op, value(right));
    let by_column = Expr::RowCompare(Box::new(RowComparison::<A> {
        left: values_of(left.fields.clone()),
        op: comparison,
        right: values_of(right.fields.clone()),
    }));
    Some(binary(
        binary(found, BinaryOp::And, as_values),
        BinaryOp::Or,
        binary(missing, BinaryOp::And, by_column),
    ))
}

fn binary<A>(left: Expr<A>, op: BinaryOp, right: Expr<A>) -> Expr<A> {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn joined<A>(op: &BinaryOp, terms: impl IntoIterator<Item = Expr<A>>) -> Option<Expr<A>> {
    terms
        .into_iter()
        .reduce(|left, right| binary(left, op.clone(), right))
}

/// `IS NULL` of each column of a row, or `IS NOT NULL` when `negated`.
fn null_tests<A: Clone>(
    fields: &[(String, Expr<A>)],
    negated: bool,
) -> impl Iterator<Item = Expr<A>> + '_ {
    fields.iter().map(move |(_, value)| Expr::IsNull {
        expr: Box::new(value.clone()),
        negated,
    })
}

/// The value of a row with these `fields`.
fn row_value<A>(fields: RowFields<A>) -> Expr<A> {
    Expr::Function(Box::new(FunctionCall {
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
    }))
}

/// The row of the relation `name`, which is `NULL` where an outer join found
/// no row of it.
fn named_row<A: Clone>(
    name: &str,
    namespaces: &[Namespace],
    outer_fields: &HashSet<String, impl BuildHasher>,
    single: bool,
    is_projection_slot: &impl Fn(&str) -> bool,
) -> Result<Expr<A>, AliasResolutionError> {
    let fields = relation_row_fields(name, namespaces, single, outer_fields, is_projection_slot)?
        .unwrap_or_default();
    if let [(_, value)] = fields.as_slice() {
        if namespaces
            .iter()
            .any(|space| space.kind == NamespaceKind::ScalarFunction && space.is_called(name))
        {
            return Ok(value.clone());
        }
    }
    let row = row_value(fields);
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
