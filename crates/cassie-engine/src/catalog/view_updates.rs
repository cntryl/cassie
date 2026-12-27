//! Which columns of a view PostgreSQL would pass a write on to. Cassie does not
//! write through views; the catalog views report what the query of the view allows.
use super::Catalog;
use crate::sql::ast::{QuerySource, QueryStatement, SelectItem, SelectStatement};

/// Views of views deeper than this count as not updatable.
const MAX_DEPTH: usize = 32;

/// For each column of `view` whether it is updatable; `None` when the view is not.
pub(super) fn columns(catalog: &Catalog, view: &str) -> Option<Vec<bool>> {
    of_view(catalog, view, 0)
}

fn of_view(catalog: &Catalog, name: &str, depth: usize) -> Option<Vec<bool>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let view = catalog.get_view(name)?;
    let database = crate::catalog::relation_database_name(&view.name)
        .unwrap_or_else(|| cassie_binder::BindingContext::default().database);
    let context = cassie_binder::BindingContext::unscoped(
        database,
        vec![
            crate::catalog::relation_schema_name(&view.name),
            "public".to_owned(),
        ],
    );
    let parsed = crate::sql::parse_statement_in_catalog(catalog, &context, &view.query).ok()?;
    let QueryStatement::Select(select) = parsed.statement else {
        return None;
    };
    if !passes_rows_on(&select) {
        return None;
    }
    let source = relation(&select.source)?;
    let base = if catalog.get_view(source).is_some() {
        Some(of_view(catalog, source, depth + 1)?)
    } else if super::schema_exists(source)
        || catalog.get_materialized_projection(source).is_some()
        || catalog.get_sequence(source).is_some()
    {
        return None;
    } else {
        None
    };
    let mut updatable = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard => match &base {
                Some(base) => updatable.extend(base),
                None => return Some(vec![true; view.schema.fields.len()]),
            },
            SelectItem::Column { name, .. } => {
                updatable.push(match &base {
                    Some(base) => column_of(catalog, source, name)
                        .and_then(|index| base.get(index).copied())
                        .unwrap_or(false),
                    None => true,
                });
            }
            SelectItem::Function { function, .. }
                if crate::sql::functions::is_aggregate_function(&function.name)
                    || crate::sql::table_sources::is_generated(&function.name) =>
            {
                return None;
            }
            SelectItem::Expr { expr, .. } if groups_or_expands(expr) => return None,
            SelectItem::WindowFunction { .. } => return None,
            SelectItem::Function { .. } | SelectItem::Expr { .. } => updatable.push(false),
        }
    }
    Some(updatable)
}

/// Whether each row of the query is one row of its source.
fn passes_rows_on(select: &SelectStatement) -> bool {
    select.ctes.is_empty()
        && !select.distinct
        && select.distinct_on.is_empty()
        && select.group_by.is_empty()
        && !select.grouping_subtotal
        && select.having.is_none()
        && select.limit.is_none()
        && select.offset.is_none()
        && select.set.is_none()
}

fn relation(source: &QuerySource) -> Option<&str> {
    match source {
        QuerySource::Collection(path) => Some(path.as_str()),
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } if column_aliases.is_empty() => relation(source),
        _ => None,
    }
}

fn column_of(catalog: &Catalog, view: &str, name: &str) -> Option<usize> {
    let column = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
    let name = column.declared_name();
    catalog
        .get_view(view)?
        .schema
        .fields
        .iter()
        .position(|field| crate::sql::ColumnIdentifierPath::same_stored_field(&field.name, &name))
}

fn groups_or_expands(expr: &crate::sql::ast::Expr) -> bool {
    expr.any_descendant_or_self(&mut |expr| {
        matches!(expr, crate::sql::ast::Expr::Function(function)
            if crate::sql::functions::is_aggregate_function(&function.name)
                || crate::sql::table_sources::is_generated(&function.name))
    })
}
