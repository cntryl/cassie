//! A qualified reference binds to the innermost FROM item that defines its qualifier, so a
//! subquery alias that reuses an enclosing alias hides the enclosing table's columns.
use super::{BindingContext, Catalog, CteScope, Expr, HashSet, SelectItem};
use crate::sql::ast::{IdentifierPath, ParsedStatement, QuerySource, QueryStatement};
use cassie_runtime::CassieError;

/// Rejects a plain qualified column of `statement` whose qualifier names one of its own FROM
/// items that has no such column. Other qualifiers stay enclosing-scope references.
pub(super) fn validate(
    statement: &ParsedStatement,
    catalog: &Catalog,
    ctes: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let QueryStatement::Select(select) = &statement.statement else {
        return Ok(());
    };
    if !select.ctes.is_empty() {
        // The local WITH definitions will be available during actual binding.
        return Ok(());
    }
    validate_join_predicates(&select.source, catalog, ctes, context)?;
    // Only base tables without column aliases list their columns completely here; table
    // functions, graph tables and other sources keep the diagnostics of the binding that follows.
    if !base_tables_only(&select.source) {
        return Ok(());
    }
    let Ok(fields) = local_fields(catalog, &select.source, ctes, context) else {
        return Ok(());
    };
    if fields.contains("*") {
        return Ok(());
    }
    let scope = Scope::new(&fields, catalog, ctes, context);
    for item in &select.projection {
        match item {
            SelectItem::Column { name, .. } => scope.column(name)?,
            SelectItem::Expr { expr, .. } => scope.expression(expr)?,
            SelectItem::Function { function, .. } => {
                function
                    .expressions()
                    .try_for_each(|expr| scope.expression(expr))?;
            }
            SelectItem::WindowFunction { .. } | SelectItem::Wildcard => {}
        }
    }
    select
        .filter
        .iter()
        .chain(&select.having)
        .chain(&select.group_by)
        .chain(select.order.iter().map(|order| &order.expr))
        .try_for_each(|expr| scope.expression(expr))
}

/// Check each ON against the inputs it owns before correlated execution can
/// retry resolution in an ancestor. Private ancestor carriers can have been
/// renamed by this point, so ownership comes from the local input names.
fn validate_join_predicates(
    source: &QuerySource,
    catalog: &Catalog,
    ctes: &CteScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let QuerySource::Join {
        left, right, on, ..
    } = source
    else {
        return Ok(());
    };
    validate_join_predicates(left, catalog, ctes, context)?;
    validate_join_predicates(right, catalog, ctes, context)?;
    if !on.any_descendant_or_self(
        &mut |expr| matches!(expr, Expr::Column(name) if name.contains('.')),
    ) {
        return Ok(());
    }
    let Ok(fields) = local_fields(catalog, source, ctes, context) else {
        // A nested WITH or other deferred source may supply the schema when
        // the subquery is fully bound.
        return Ok(());
    };
    if fields.contains("*") {
        return Ok(());
    }
    Scope::new(&fields, catalog, ctes, context).expression(on)
}

/// The early check sees the written FROM, before the ordinary binder has
/// resolved the current database or lowered an explicit column alias list.
fn local_fields(
    catalog: &Catalog,
    source: &QuerySource,
    ctes: &CteScope<'_>,
    context: &BindingContext,
) -> Result<HashSet<String>, CassieError> {
    let mut resolved = source.clone();
    let mut aliases = HashSet::new();
    resolve(&mut resolved, catalog, ctes, context, &mut aliases)?;
    let mut fields = super::select::source_fields(catalog, &resolved, ctes)?;
    fields.extend(aliases);
    Ok(fields)
}

fn resolve(
    source: &mut QuerySource,
    catalog: &Catalog,
    ctes: &CteScope<'_>,
    context: &BindingContext,
    aliases: &mut HashSet<String>,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Collection(path) => {
            if let Some(name) = crate::sql::cte_identity::reference_name(path)
                .filter(|name| ctes.contains_key(*name))
            {
                *source = QuerySource::Cte(name.to_owned());
            } else {
                let resolved = super::resolve_relation_path(path, catalog, context)?;
                *path = IdentifierPath::parse(&resolved).map_err(CassieError::Planner)?;
            }
        }
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            let qualifier = cassie_binder::aliases::qualifier(alias);
            aliases.extend(
                column_aliases
                    .iter()
                    .map(|field| format!("{qualifier}.{field}")),
            );
            resolve(source, catalog, ctes, context, aliases)?;
        }
        QuerySource::Join { left, right, .. } => {
            resolve(left, catalog, ctes, context, aliases)?;
            resolve(right, catalog, ctes, context, aliases)?;
        }
        QuerySource::TableSample { source, .. } => {
            resolve(source, catalog, ctes, context, aliases)?;
        }
        _ => {}
    }
    Ok(())
}

fn base_tables_only(source: &QuerySource) -> bool {
    match source {
        QuerySource::Collection(_) => true,
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } => column_aliases.is_empty() && base_tables_only(source),
        QuerySource::TableSample { source, .. } => base_tables_only(source),
        QuerySource::Join { left, right, .. } => base_tables_only(left) && base_tables_only(right),
        _ => false,
    }
}

struct Scope<'a> {
    qualifiers: HashSet<&'a str>,
    fields: &'a HashSet<String>,
    catalog: &'a Catalog,
    ctes: &'a CteScope<'a>,
    context: &'a BindingContext,
}

impl<'a> Scope<'a> {
    fn new(
        fields: &'a HashSet<String>,
        catalog: &'a Catalog,
        ctes: &'a CteScope<'a>,
        context: &'a BindingContext,
    ) -> Self {
        Self {
            qualifiers: fields
                .iter()
                .filter(|name| {
                    !name.starts_with("__cassie_ambiguous__.")
                        && !name.starts_with("__cassie_identity__.")
                })
                .filter_map(|name| name.rsplit_once('.').map(|(qualifier, _)| qualifier))
                .collect(),
            fields,
            catalog,
            ctes,
            context,
        }
    }

    fn expression(&self, expr: &Expr) -> Result<(), CassieError> {
        match expr {
            Expr::Column(name) => return self.column(name),
            Expr::Exists(statement) => {
                return validate(statement, self.catalog, self.ctes, self.context)
            }
            Expr::Subquery(subquery) => {
                validate(&subquery.query, self.catalog, self.ctes, self.context)?;
            }
            _ => {}
        }
        expr.try_visit_children(|child| self.expression(child))
    }

    fn column(&self, name: &str) -> Result<(), CassieError> {
        let plain = name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
        });
        let Some((qualifier, field)) = name.rsplit_once('.').filter(|_| plain) else {
            return Ok(());
        };
        // An alias qualifies its fields by a carrier derived from the alias name.
        let carrier = cassie_binder::aliases::qualifier(qualifier);
        let defined_here =
            self.qualifiers.contains(qualifier) || self.qualifiers.contains(carrier.as_str());
        if !defined_here
            || self.fields.contains(name)
            || self.fields.contains(&format!("{carrier}.{field}"))
        {
            return Ok(());
        }
        Err(CassieError::UndefinedColumn(name.to_string()))
    }
}
