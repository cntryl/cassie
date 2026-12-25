//! A quoted table name with capitals as a column qualifier.
//!
//! Joined rows are qualified by folded table names, which lose the case that a
//! quoted name keeps. Such a table is therefore joined under an alias of its
//! exact name, as if the query had written `"Mix" AS "Mix"`. The only table of
//! a `LATERAL` or correlated query keeps its name, and its columns are written
//! alone.

use super::own_qualifier::output_takes;
use super::{
    BindingContext, Catalog, CteScope, Expr, HashSet, QuerySource, SelectItem, SelectStatement,
};
use crate::sql::ast::{IdentifierComponent, IdentifierPath};
use crate::sql::ColumnIdentifierPath;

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
}

/// Joins each table of `select` whose name needs quotes under that name, and
/// writes the references to it with it.
pub(super) fn alias_quoted_tables(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) {
    if !matches!(select.source, QuerySource::Join { .. }) {
        return;
    }
    let mut joined = Joined::default();
    names_of(&select.source, scope, &mut joined.names);
    wrap(&mut select.source, catalog, scope, context, &mut joined);
    if joined.quoted.is_empty() {
        return;
    }
    rewrite_conditions(&mut select.source, &joined);
    let mut rename = |name: &mut String| rewrite_name(name, &joined);
    clause_names(select, &mut rename);
    for expr in &mut select.distinct_on {
        each_name(expr, &mut rename);
    }
    for order in &mut select.order {
        each_name(&mut order.expr, &mut rename);
    }
}

/// Writes a reference to the only table of a correlated `select` with its column
/// alone, where it names that table by a quoted spelling that no known field
/// has, as `"Mix".c` does. A column of the table itself comes before one of the
/// outer row. The source is bound, so its path is the resolved one, which a
/// session cannot resolve again.
pub(super) fn strip_correlated_own_qualifiers(
    select: &mut SelectStatement,
    (known_fields, own_fields): (&HashSet<String>, &HashSet<String>),
    scope: &CteScope<'_>,
) {
    let QuerySource::Collection(path) = &select.source else {
        return;
    };
    if known_fields.contains("*") {
        return;
    }
    let Some(name) = table_name(path, scope) else {
        return;
    };
    let table = relation(name, path);
    let column_of = |name: &str| -> Option<String> {
        if known_fields.contains(name) {
            return None;
        }
        let written = components(name)?;
        let [qualifier @ .., _] = written.as_slice() else {
            return None;
        };
        if !names_relation(&table, qualifier) {
            return None;
        }
        let field = ColumnIdentifierPath::parse(name).ok()?.field_lookup_key();
        own_fields.contains(&field).then_some(field)
    };
    clause_names(select, &mut |name| {
        if let Some(field) = column_of(name) {
            *name = field;
        }
    });
    // A bare sort key is an output's name first.
    let projection = &select.projection;
    let sorted = select.order.iter_mut().map(|order| &mut order.expr);
    for expr in select.distinct_on.iter_mut().chain(sorted) {
        each_name(expr, &mut |name| {
            let field = column_of(name);
            if let Some(field) = field.filter(|field| !output_takes(field, projection)) {
                *name = field;
            }
        });
    }
}

/// Applies `rename` to the column names of the select list, `WHERE`, `HAVING`
/// and `GROUP BY` of `select`, though not to those of their subqueries.
fn clause_names(select: &mut SelectStatement, rename: &mut dyn FnMut(&mut String)) {
    for item in &mut select.projection {
        match item {
            SelectItem::Column { name, .. } => rename(name),
            SelectItem::Expr { expr, .. } => each_name(expr, rename),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    each_name(expr, rename);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                {
                    each_name(expr, rename);
                }
                for order in &mut function.order_by {
                    each_name(&mut order.expr, rename);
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
    {
        each_name(expr, rename);
    }
}

/// The table `name` at the resolved `path` as its qualifiers can name it.
fn relation(name: &str, path: &IdentifierPath) -> Relation {
    Relation {
        name: name.to_owned(),
        alias: crate::catalog::canonical_identifier_component(name),
        path: path.values().map(str::to_owned).collect(),
    }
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
            joined.quoted.push(relation(&name, &resolved));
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
        each_name(on, &mut |name| rewrite_name(name, joined));
    }
}

/// Subqueries resolve their outer references against the aliases themselves.
fn each_name(expr: &mut Expr, rename: &mut dyn FnMut(&mut String)) {
    if let Expr::Column(name) = expr {
        rename(name);
        return;
    }
    let _ = expr.try_visit_children_mut::<()>(|child| {
        each_name(child, rename);
        Ok(())
    });
}

/// The components of the column `name`, which can have a database, a schema and
/// a table before it. An unquoted one folds to lower case.
fn components(name: &str) -> Option<Vec<IdentifierComponent>> {
    let path = ColumnIdentifierPath::parse_sql(name).ok()?;
    let fold = |component: &IdentifierComponent| {
        if component.is_delimited() {
            component.clone()
        } else {
            IdentifierComponent::undelimited(component.value().to_ascii_lowercase())
        }
    };
    Some(path.components().iter().map(fold).collect())
}

/// Writes `name` with the alias of the table it is qualified by.
fn rewrite_name(name: &mut String, joined: &Joined) {
    let Some(written) = components(name) else {
        return;
    };
    let [qualifier @ .., column] = written.as_slice() else {
        return;
    };
    let mut found = joined
        .quoted
        .iter()
        .filter(|relation| names_relation(relation, qualifier));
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

/// Whether `qualifier` names `relation`.
fn names_relation(relation: &Relation, qualifier: &[IdentifierComponent]) -> bool {
    // A qualifier of another case can name a subquery, a `WITH` query or a
    // relation of an enclosing query.
    if qualifier.last().map(IdentifierComponent::value) != Some(relation.name.as_str()) {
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
}
