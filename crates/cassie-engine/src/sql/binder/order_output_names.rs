//! A bare name in `ORDER BY` or `DISTINCT ON` that several relations of a join
//! have names the output of that name, as PostgreSQL reads it. The key is
//! replaced with what that output reads, which then binds like any other.

use super::{
    namespaces, qualified_wildcard_namespace, Catalog, CteScope, Expr, Namespace, QuerySource,
    SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use cassie_binder::aliases::{resolve_reference_with_outer, AliasResolutionError};
use cassie_runtime::CassieError;
use std::collections::HashSet;

/// Replaces each such key of `select`, whose names are still as written.
///
/// # Errors
///
/// Returns that the name is ambiguous when outputs of it read different things.
pub(in crate::sql::binder) fn read_shared_names(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if !matches!(select.source, QuerySource::Join { .. }) {
        return Ok(());
    }
    let mut keys = select
        .order
        .iter_mut()
        .map(|order| &mut order.expr)
        .chain(&mut select.distinct_on)
        .filter(|expr| matches!(&**expr, Expr::Column(name) if is_bare(name)))
        .peekable();
    if keys.peek().is_none() {
        return Ok(());
    }
    let mut spaces = Vec::new();
    // A source whose columns cannot be listed is reported where it is bound.
    if namespaces(&select.source, catalog, scope, &mut spaces).is_err() {
        return Ok(());
    }
    for key in keys {
        let Expr::Column(name) = &*key else {
            continue;
        };
        if !matches!(
            resolve_reference_with_outer(name, &spaces, false, lateral_fields),
            Err(AliasResolutionError::AmbiguousColumn(_))
        ) {
            continue;
        }
        let Some(read) = output_read(&select.projection, &spaces, name)? else {
            continue;
        };
        // A bare column could be taken for another output of its name.
        let bound = match &read {
            Expr::Column(column) if is_bare(column) => {
                resolve_reference_with_outer(column, &spaces, false, lateral_fields).ok()
            }
            _ => None,
        };
        *key = bound.map_or(read, Expr::Column);
    }
    Ok(())
}

fn is_bare(name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
}

/// What the outputs named `name` read, when there are some and they all read
/// the same. `None` also for a window result, which no expression stands for.
fn output_read(
    projection: &[SelectItem],
    spaces: &[Namespace],
    name: &str,
) -> Result<Option<Expr>, CassieError> {
    let ambiguous = || CassieError::AmbiguousColumn(name.to_owned());
    let key = ColumnIdentifierPath::reference_field_key(name);
    let mut found: Option<Expr> = None;
    for item in projection {
        let read = match item {
            // Every relation that shares the name puts its column here.
            SelectItem::Wildcard => return Err(ambiguous()),
            SelectItem::Column { name: column, .. }
                if ColumnIdentifierPath::is_qualified_wildcard(column) =>
            {
                if !has_column(column, spaces, name) {
                    continue;
                }
                let relation = column.strip_suffix(".*").unwrap_or(column);
                Expr::Column(format!("{relation}.{name}"))
            }
            _ if ColumnIdentifierPath::stored_field_key(&item.output_name()) != key => continue,
            SelectItem::Column { name: column, .. } => Expr::Column(column.clone()),
            SelectItem::Expr { expr, .. } => expr.clone(),
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::WindowFunction { .. } => return Ok(None),
        };
        match &found {
            None => found = Some(read),
            Some(first) if reads_the_same(first, &read) => {}
            Some(_) => return Err(ambiguous()),
        }
    }
    Ok(found)
}

/// Whether the relation of the qualified `*` in `wildcard` has a column `name`.
fn has_column(wildcard: &str, spaces: &[Namespace], name: &str) -> bool {
    let Ok(path) = ColumnIdentifierPath::parse(name) else {
        return false;
    };
    let field = path.field_lookup_key();
    qualified_wildcard_namespace(wildcard, spaces)
        .is_ok_and(|space| space.fields.iter().any(|(visible, _)| *visible == field))
}

fn reads_the_same(left: &Expr, right: &Expr) -> bool {
    match (left, right) {
        (Expr::Column(left), Expr::Column(right)) => {
            let key = |column: &str| {
                ColumnIdentifierPath::parse(column)
                    .map(|path| path.lookup_key())
                    .ok()
            };
            key(left) == key(right)
        }
        _ => left.structurally_eq(right),
    }
}
