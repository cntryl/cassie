//! A quoted table name with capitals as a column qualifier in a join.
//!
//! Joined rows are qualified by folded table names, which lose the case that a
//! quoted name keeps. Such a table is therefore joined under an alias of its
//! exact name, as if the query had written `"Mix" AS "Mix"`.

use super::{BindingContext, Catalog, CteScope, Expr, QuerySource, SelectItem, SelectStatement};
use crate::sql::ast::{IdentifierComponent, IdentifierPath};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;
use std::cell::OnceCell;

/// A joined table under its exact name.
struct Relation {
    /// Its name as written.
    name: String,
    /// The alias that now stands for it.
    alias: String,
    /// The components of its resolved path.
    path: Vec<String>,
}

#[derive(Default)]
struct Joined {
    /// The names of all joined relations.
    names: Vec<String>,
    quoted: Vec<Relation>,
    /// A qualifier that names no joined table as it is spelled.
    refused: OnceCell<String>,
}

/// Joins each table of `select` whose name needs quotes under that name, and
/// writes the references to it with it.
///
/// # Errors
///
/// Returns an error for a qualifier that differs from such a name in case.
pub(super) fn alias_quoted_tables(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if !matches!(select.source, QuerySource::Join { .. }) {
        return Ok(());
    }
    let mut joined = Joined::default();
    names_of(&select.source, scope, &mut joined.names);
    wrap(&mut select.source, catalog, scope, context, &mut joined);
    if joined.quoted.is_empty() {
        return Ok(());
    }
    rewrite_conditions(&mut select.source, &joined);
    for item in &mut select.projection {
        match item {
            SelectItem::Column { name, .. } => rewrite_name(name, &joined),
            SelectItem::Expr { expr, .. } => rewrite(expr, &joined),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    rewrite(expr, &joined);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                {
                    rewrite(expr, &joined);
                }
                for order in &mut function.order_by {
                    rewrite(&mut order.expr, &joined);
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.group_by)
        .chain(&mut select.distinct_on)
    {
        rewrite(expr, &joined);
    }
    for order in &mut select.order {
        rewrite(&mut order.expr, &joined);
    }
    joined.refused.get().map_or(Ok(()), |qualifier| {
        Err(CassieError::Planner(format!(
            "unknown relation qualifier '{qualifier}'"
        )))
    })
}

/// The local name of a table that is read from the catalog.
fn table_name<'a>(path: &'a IdentifierPath, scope: &CteScope<'_>) -> Option<&'a str> {
    if crate::sql::cte_identity::reference_name(path).is_some_and(|name| scope.contains_key(name)) {
        return None;
    }
    path.local_component().map(IdentifierComponent::value)
}

fn names_of(source: &QuerySource, scope: &CteScope<'_>, names: &mut Vec<String>) {
    match source {
        QuerySource::Join { left, right, .. } => {
            names_of(left, scope, names);
            names_of(right, scope, names);
        }
        QuerySource::TableSample { source, .. } => names_of(source, scope, names),
        QuerySource::Collection(path) => {
            names.extend(table_name(path, scope).map(str::to_owned));
        }
        QuerySource::Aliased { alias, .. } => {
            let alias = ColumnIdentifierPath::parse(alias);
            names.extend(alias.map(|path| path.declared_name()));
        }
        _ => {}
    }
}

fn wrap(
    source: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
    joined: &mut Joined,
) {
    match source {
        QuerySource::Join { left, right, .. } => {
            wrap(left, catalog, scope, context, joined);
            wrap(right, catalog, scope, context, joined);
        }
        QuerySource::Collection(path) => {
            let Some(name) = table_name(path, scope).map(str::to_owned) else {
                return;
            };
            let alias = crate::catalog::canonical_identifier_component(&name);
            // Two tables of one name stay apart by their schemas.
            let named = joined.names.iter().filter(|other| **other == name).count();
            if alias == name || named != 1 {
                return;
            }
            let Ok(resolved) = super::resolve_relation_path(path, catalog, context) else {
                return;
            };
            let Ok(resolved) = IdentifierPath::parse(&resolved) else {
                return;
            };
            joined.quoted.push(Relation {
                name,
                alias: alias.clone(),
                path: resolved.values().map(str::to_owned).collect(),
            });
            let table = std::mem::replace(source, QuerySource::SingleRow);
            *source = QuerySource::Aliased {
                source: Box::new(table),
                alias,
                column_aliases: Vec::new(),
            };
        }
        _ => {}
    }
}

fn rewrite_conditions(source: &mut QuerySource, joined: &Joined) {
    if let QuerySource::Join {
        left, right, on, ..
    } = source
    {
        rewrite_conditions(left, joined);
        rewrite_conditions(right, joined);
        rewrite(on, joined);
    }
}

/// Subqueries resolve their outer references against the aliases themselves.
fn rewrite(expr: &mut Expr, joined: &Joined) {
    if let Expr::Column(name) = expr {
        rewrite_name(name, joined);
        return;
    }
    let _ = expr.try_visit_children_mut::<()>(|child| {
        rewrite(child, joined);
        Ok(())
    });
}

/// Writes `name` with the alias of the table it is qualified by.
fn rewrite_name(name: &mut String, joined: &Joined) {
    let Ok(path) = IdentifierPath::parse(name) else {
        return;
    };
    let [qualifier @ .., column] = path.components() else {
        return;
    };
    let Some(table) = qualifier.last().map(IdentifierComponent::value) else {
        return;
    };
    // A relation of exactly that name is meant before one that differs in case.
    let exact = joined.names.iter().any(|other| other == table);
    // The alias is the folded name, which is not the name of the table: the
    // parser drops the quotes of a lower case qualifier, so `mix` and `"mix"`
    // arrive alike, and neither names `"Mix"`.
    if !exact && joined.quoted.iter().any(|relation| relation.alias == table) {
        let _ = joined.refused.set(table.to_owned());
        return;
    }
    let mut found = joined.quoted.iter().filter(|relation| {
        if exact && relation.name != table {
            return false;
        }
        let Some(start) = relation.path.len().checked_sub(qualifier.len()) else {
            return false;
        };
        relation.path[start..]
            .iter()
            .zip(qualifier)
            .all(|(own, written)| {
                // Only an unquoted schema name may differ in case.
                own == written.value()
                    || (!written.is_delimited() && own.eq_ignore_ascii_case(written.value()))
            })
    });
    let relation = found.next().filter(|_| found.next().is_none());
    let Some(relation) = relation else {
        return;
    };
    let column = if column.value() == "*" {
        "*".to_string()
    } else {
        crate::catalog::canonical_identifier_component(column.value())
    };
    *name = format!("{}.{column}", relation.alias);
}
