//! Lower a visible alias namespace to existing physical field references.
//!
//! Single-relation lowering preserves Collection access paths. Join wrappers
//! retain the underlying source and supply distinct runtime row qualifiers.

use super::{Catalog, CteScope, Expr, QuerySource, SelectItem, SelectStatement};
use crate::sql::ast::JoinKind;
use crate::sql::ColumnIdentifierPath;
use cassie_binder::aliases::{self as alias_semantics, AliasResolutionError, Namespace};
use cassie_runtime::CassieError;

/// Ordered visible-to-physical fields of a SQL relation.
pub(super) fn columns(
    source: &QuerySource,
    aliases: &[String],
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<(String, String)>, CassieError> {
    all_columns(source, aliases, catalog, scope)
}

fn all_columns(
    source: &QuerySource,
    aliases: &[String],
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<(String, String)>, CassieError> {
    let names = match source {
        QuerySource::Values { rows } => super::values::names(rows).collect(),

        QuerySource::Collection(_) => {
            let ctes = scope
                .iter()
                .map(|(name, binding)| {
                    (
                        name.clone(),
                        crate::types::Schema {
                            fields: binding.row_fields.clone(),
                        },
                    )
                })
                .collect();
            super::inference::infer_source_output(
                source,
                catalog,
                &ctes,
                &super::HashMap::new(),
                scope.declared_oids,
                None,
            )?
            .fields
            .into_iter()
            .map(|field| field.name)
            .collect::<Vec<_>>()
        }
        QuerySource::Cte(name) => {
            let binding = scope
                .get(name)
                .ok_or_else(|| CassieError::CollectionNotFound(name.clone()))?;
            if aliases.len() > binding.visible.len() {
                return Err(CassieError::Planner(
                    "relation alias list has more names than source columns".into(),
                ));
            }
            return alias_semantics::ordered_fields(
                binding
                    .visible
                    .iter()
                    .zip(&binding.row_fields)
                    .map(|(name, row)| (name.as_str(), row.name.as_str())),
                aliases,
            )
            .map_err(alias_resolution_error);
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            return all_columns(source, aliases, catalog, scope);
        }
        QuerySource::Subquery { select, .. } => {
            let names = subquery_names(select, catalog, scope)?;
            let fields = names.iter().map(|name| (name.as_str(), name.as_str()));
            return alias_semantics::ordered_fields(fields, aliases)
                .map_err(alias_resolution_error);
        }
        QuerySource::TableFunction { .. } => {
            (super::select::table_function_columns(source)
                .into_iter()
                .map(|(name, _)| name)
                .collect())
        }
        QuerySource::SingleRow => Vec::new(),
        QuerySource::Join { .. } => {
            return Err(CassieError::Planner(
                "ordinary aliases require a collection or CTE".into(),
            ));
        }
    };
    let fields = names.iter().map(|name| (name.as_str(), name.as_str()));
    alias_semantics::ordered_fields(fields, aliases).map_err(alias_resolution_error)
}

fn namespaces(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    result: &mut Vec<Namespace>,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            let name = ColumnIdentifierPath::parse(alias)
                .map_err(CassieError::Planner)?
                .declared_name();
            if result.iter().any(|namespace| namespace.name == name) {
                return Err(CassieError::Planner(format!(
                    "duplicate relation alias '{name}'"
                )));
            }
            let fields = columns(source, column_aliases, catalog, scope)?;
            result.push(Namespace {
                nullable: false,
                qualifier_only: false,
                hidden: match source.as_ref() {
                    QuerySource::Collection(name) => crate::catalog::qualifier_variants(name),
                    _ => Vec::new(),
                },
                name,
                qualifier: alias_semantics::qualifier(alias),
                identities: Vec::new(),
                fields,
                reserved_identity: base_identity(source, catalog),
            });
        }
        QuerySource::Join {
            left, right, kind, ..
        } => {
            let first = result.len();
            namespaces(left, catalog, scope, result)?;
            let middle = result.len();
            namespaces(right, catalog, scope, result)?;
            let (left, right) = result[first..].split_at_mut(middle - first);
            if matches!(kind, JoinKind::Right | JoinKind::Full) {
                for space in left {
                    space.nullable = true;
                }
            }
            if matches!(kind, JoinKind::Left | JoinKind::Full) {
                for space in right {
                    space.nullable = true;
                }
            }
        }
        QuerySource::TableSample { source, .. } => namespaces(source, catalog, scope, result)?,
        QuerySource::Collection(name) => result.push(Namespace {
            nullable: false,
            qualifier_only: false,
            name: name.to_string(),
            qualifier: name.to_string(),
            hidden: Vec::new(),
            identities: Vec::new(),
            fields: columns(source, &[], catalog, scope)?,
            reserved_identity: base_identity(source, catalog),
        }),
        QuerySource::Cte(name) => {
            let fields = columns(source, &[], catalog, scope)?;
            result.push(Namespace {
                nullable: false,
                qualifier_only: false,
                name: name.clone(),
                qualifier: crate::sql::cte_identity::qualifier(name),
                hidden: Vec::new(),
                identities: Vec::new(),
                fields,
                reserved_identity: false,
            });
        }
        QuerySource::TableFunction { name, .. } => {
            result.push(Namespace {
                nullable: false,
                qualifier_only: false,
                name: name.clone(),
                qualifier: name.clone(),
                hidden: Vec::new(),
                identities: Vec::new(),
                fields: columns(source, &[], catalog, scope)?,
                reserved_identity: false,
            });
        }
        QuerySource::Subquery { alias, .. } => {
            let fields = columns(source, &[], catalog, scope)?;
            result.push(Namespace {
                nullable: false,
                qualifier_only: false,
                name: alias.clone(),
                qualifier: alias.clone(),
                hidden: Vec::new(),
                identities: Vec::new(),
                fields,
                reserved_identity: false,
            });
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
    Ok(())
}

fn reference(name: &str, namespaces: &[Namespace], single: bool) -> Result<String, CassieError> {
    if crate::sql::projection_slot::ProjectionSlot::parse(name).is_some() {
        return Ok(name.to_string());
    }
    alias_semantics::resolve_reference(name, namespaces, single).map_err(alias_resolution_error)
}

fn alias_resolution_error(error: AliasResolutionError) -> CassieError {
    match error {
        AliasResolutionError::InvalidReference(message)
        | AliasResolutionError::Planner(message) => CassieError::Planner(message),
        AliasResolutionError::AmbiguousColumn(name) => CassieError::AmbiguousColumn(name),
        AliasResolutionError::UndefinedColumn(name) => CassieError::UndefinedColumn(name),
        AliasResolutionError::Unsupported(message) => CassieError::Unsupported(message),
        AliasResolutionError::TooManyColumnAliases => CassieError::Planner(
            "relation alias list has more names than source columns".to_owned(),
        ),
    }
}

fn rewrite(expr: &mut Expr, spaces: &[Namespace], single: bool) -> Result<(), CassieError> {
    rewrite_with_outer(expr, spaces, single, &std::collections::HashSet::new())
}

fn reference_with_outer(
    name: &str,
    spaces: &[Namespace],
    single: bool,
    lateral_fields: &std::collections::HashSet<String>,
) -> Result<String, CassieError> {
    if crate::sql::projection_slot::ProjectionSlot::parse(name).is_some() {
        return Ok(name.to_string());
    }
    alias_semantics::resolve_reference_with_outer(name, spaces, single, lateral_fields)
        .map_err(alias_resolution_error)
}

fn rewrite_with_outer(
    expr: &mut Expr,
    spaces: &[Namespace],
    single: bool,
    lateral_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        reject_physical_identity(name, spaces, lateral_fields)?;
    }
    let is_projection_slot =
        |name: &str| crate::sql::projection_slot::ProjectionSlot::parse(name).is_some();
    alias_semantics::rewrite_expression(
        expr,
        spaces,
        single,
        lateral_fields,
        &is_projection_slot,
        &mut nested::rewrite,
        &alias_resolution_error,
    )
}

pub(super) fn lower_join_on(
    source: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    outer_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    if !has_alias(source) {
        return Ok(());
    }
    let mut spaces = Vec::new();
    condition_namespaces(source, catalog, scope, &mut spaces)?;
    if spaces.is_empty() {
        return Ok(());
    }
    if let QuerySource::Join { on, .. } = source {
        relation_row::refuse_missing_rows(on, &spaces, outer_fields)?;
        rewrite_with_outer(on, &spaces, false, outer_fields)?;
    }
    Ok(())
}

/// The relations that the condition of the join `source` reads. It has rows of
/// both sides, so that only the joins within them can leave a row out.
fn condition_namespaces(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    result: &mut Vec<Namespace>,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Join { left, right, .. } => {
            namespaces(left, catalog, scope, result)?;
            namespaces(right, catalog, scope, result)
        }
        _ => namespaces(source, catalog, scope, result),
    }
}

pub(super) fn lower_select(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_fields: &std::collections::HashSet<String>,
    set_result: bool,
) -> Result<(), CassieError> {
    let needs_lowering = needs_namespace_lowering(select, catalog);
    if !needs_lowering && !relation_row::may_be_in(select) {
        if mentions_physical_identity(select) {
            let mut spaces = Vec::new();
            namespaces(&select.source, catalog, scope, &mut spaces)?;
            replace_hidden_group_outputs(select, &spaces, lateral_fields)?;
            reject_select_physical_identity(select, &spaces, lateral_fields)?;
        }
        return star::expand(select, catalog, scope);
    }
    let mut spaces = Vec::new();
    namespaces(&select.source, catalog, scope, &mut spaces)?;
    let has_rows = relation_row::select_from(select, &spaces, lateral_fields);
    if !needs_lowering && !has_rows {
        return star::expand(select, catalog, scope);
    }
    if spaces.is_empty() {
        if let Some(name) = select.projection.iter().find_map(qualified_wildcard_name) {
            return Err(unknown_wildcard_qualifier(name));
        }
        return Ok(());
    }
    let correlated = select_contains_exists(select);
    let mut output_aliases = super::collect_projection_aliases(select);
    let single = !correlated
        && !collides_with_outer_source(&spaces, lateral_fields)
        && !qualified_order_collision(select, &spaces, &output_aliases)
        && matches!(&select.source, QuerySource::Aliased { source, .. }
        if matches!(source.as_ref(), QuerySource::Collection(_)));
    let has_declared_id = declares_id(&spaces);
    let mut projection = Vec::new();
    for mut item in std::mem::take(&mut select.projection) {
        if expand_wildcard_item(&item, &mut projection, &spaces, single, has_declared_id)? {
            continue;
        }
        match &mut item {
            SelectItem::Column { name, .. } if is_slot(name) => bind_slot(name, &spaces, single),
            SelectItem::Column { name, alias } => {
                let output = ColumnIdentifierPath::parse(name)
                    .map_err(CassieError::Planner)?
                    .declared_name();
                *name = reference_with_outer(name, &spaces, single, lateral_fields)?;
                if alias.is_none() {
                    *alias = Some(output);
                }
            }
            SelectItem::Expr { expr, .. } => {
                rewrite_with_outer(expr, &spaces, single, lateral_fields)?;
            }
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    rewrite_with_outer(expr, &spaces, single, lateral_fields)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                {
                    rewrite_with_outer(expr, &spaces, single, lateral_fields)?;
                }
                for order in &mut function.order_by {
                    rewrite_with_outer(&mut order.expr, &spaces, single, lateral_fields)?;
                }
            }
            SelectItem::Wildcard => unreachable!(),
        }
        projection.push(item);
    }
    select.projection = projection;
    if set_result {
        // Global set ordering addresses exported result names, after projection.
        output_aliases.extend(super::collect_projection_aliases(select));
    }
    replace_hidden_group_outputs(select, &spaces, lateral_fields)?;
    relation_row::rename_grouped_outputs(select, &spaces, lateral_fields, &output_aliases)?;
    rewrite_source_clauses(select, &spaces, single, lateral_fields, &output_aliases)?;
    for order in &mut select.order {
        if let Expr::Column(name) = &order.expr {
            if ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
                && output_aliases.contains(&ColumnIdentifierPath::reference_field_key(name))
            {
                continue;
            }
        }
        rewrite_with_outer(&mut order.expr, &spaces, single, lateral_fields)?;
    }
    if single {
        let source = std::mem::replace(&mut select.source, QuerySource::SingleRow);
        if let QuerySource::Aliased { source, .. } = source {
            select.source = *source;
        }
    }
    Ok(())
}

fn is_slot(name: &str) -> bool {
    crate::sql::projection_slot::ProjectionSlot::parse(name).is_some()
}

/// Has the projection slot `name` read the rows of an aliased relation, which
/// hold its columns under other names. The slot counts the visible ones. The
/// rows of a `single` table have no qualifier.
fn bind_slot(name: &mut String, spaces: &[Namespace], single: bool) {
    let Some(bound) = crate::sql::projection_slot::ProjectionSlot::parse(name)
        .and_then(|slot| bound_slot(&slot, spaces, single))
    else {
        return;
    };
    *name = bound;
}

fn bound_slot(
    slot: &crate::sql::projection_slot::ProjectionSlot<'_>,
    spaces: &[Namespace],
    single: bool,
) -> Option<String> {
    let path = ColumnIdentifierPath::parse(slot.column).ok()?;
    let (qualifier, field) = (path.namespace_qualifier()?, path.field_lookup_key());
    let space = spaces
        .iter()
        .find(|space| space.name == qualifier && space.qualifier != qualifier)?;
    let (index, (_, physical)) = space
        .fields
        .iter()
        .enumerate()
        .filter(|(_, (visible, _))| *visible == field)
        .nth(slot.occurrence)?;
    let alike = |fields: &[(String, String)]| {
        let held = fields.iter().filter(|(_, held)| held == physical);
        held.count()
    };
    let name = if single {
        physical.clone()
    } else {
        format!("{}.{physical}", space.qualifier)
    };
    Some(if alike(&space.fields) > 1 {
        crate::sql::projection_slot::encode(&name, alike(&space.fields[..index]))
    } else {
        name
    })
}

/// Reusing the collection's physical qualifier would hide an admitted
/// enclosing reference to that same collection. Retain only this carrier.
fn collides_with_outer_source(
    spaces: &[Namespace],
    lateral_fields: &std::collections::HashSet<String>,
) -> bool {
    lateral_fields.iter().any(|name| {
        ColumnIdentifierPath::parse(name)
            .ok()
            .and_then(|path| path.namespace_qualifier())
            .is_some_and(|qualifier| spaces.iter().any(|space| space.hidden.contains(&qualifier)))
    })
}

fn needs_namespace_lowering(select: &SelectStatement, catalog: &Catalog) -> bool {
    let has_qualified_wildcard = select
        .projection
        .iter()
        .any(|item| qualified_wildcard_name(item).is_some());
    // Expand a generated CTE's bare wildcard while each input column still
    // has a source. Output labels may repeat across a join or a later item.
    let generated_wildcard = select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
        && select.ctes.iter().any(|cte| {
            (cte.search.is_some() || cte.cycle.is_some())
                && super::validation::source_cte_reference_count(&select.source, &cte.name) > 0
        });
    let carried_wildcard = select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
        && match &select.source {
            QuerySource::Collection(name) => {
                catalog.get_view(name).is_some()
                    || catalog.get_materialized_projection(name).is_some()
                    || crate::catalog::virtual_views::schema(name).is_some()
            }
            QuerySource::SingleRow => false,
            _ => true,
        };
    has_alias(&select.source) || has_qualified_wildcard || generated_wildcard || carried_wildcard
}

fn qualified_wildcard_namespace<'a>(
    name: &str,
    spaces: &'a [Namespace],
) -> Result<&'a Namespace, CassieError> {
    let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
    let rendered_qualifier = name.strip_suffix(".*").unwrap_or(name);
    let qualifier = path.namespace_qualifier();
    spaces
        .iter()
        .find(|space| {
            qualifier
                .as_deref()
                .is_some_and(|qualifier| space.name == qualifier || space.qualifier == qualifier)
                || space.name == rendered_qualifier
                || space.qualifier == rendered_qualifier
                || names_unaliased_relation(space, rendered_qualifier)
        })
        .ok_or_else(|| {
            let qualifier = qualifier.unwrap_or_else(|| rendered_qualifier.to_string());
            CassieError::Planner(format!("unknown relation qualifier '{qualifier}'"))
        })
}

/// An unaliased relation is addressed by any trailing part of its resolved
/// path: `t`, `schema.t` or `database.schema.t`.
fn names_unaliased_relation(space: &Namespace, written: &str) -> bool {
    space.name == space.qualifier
        && crate::catalog::qualifier_variants(written)
            .first()
            .is_some_and(|written| {
                crate::catalog::qualifier_variants(&space.name).contains(written)
            })
}

fn unknown_wildcard_qualifier(name: &str) -> CassieError {
    let qualifier = name.strip_suffix(".*").unwrap_or(name);
    CassieError::Planner(format!("unknown relation qualifier '{qualifier}'"))
}

fn rewrite_source_clauses(
    select: &mut SelectStatement,
    spaces: &[Namespace],
    single: bool,
    lateral_fields: &std::collections::HashSet<String>,
    output_aliases: &super::HashSet<String>,
) -> Result<(), CassieError> {
    for expr in select
        .filter
        .iter_mut()
        .chain(&mut select.having)
        .chain(&mut select.limit)
        .chain(&mut select.offset)
    {
        rewrite_with_outer(expr, spaces, single, lateral_fields)?;
    }
    for expr in select.group_by.iter_mut().chain(&mut select.distinct_on) {
        let names_output = matches!(expr, Expr::Column(name)
            if ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
                && output_aliases.contains(&ColumnIdentifierPath::reference_field_key(name)));
        if !names_output {
            rewrite_with_outer(expr, spaces, single, lateral_fields)?;
        }
    }
    Ok(())
}

fn select_contains_exists(select: &SelectStatement) -> bool {
    let has_exists = |expr: &Expr| expr.any_descendant_or_self(&mut Expr::is_subquery_node);
    select.filter.as_ref().is_some_and(has_exists)
        || select.having.as_ref().is_some_and(has_exists)
        || select.order.iter().any(|order| has_exists(&order.expr))
        || select.projection.iter().any(|item| match item {
            SelectItem::Expr { expr, .. } => has_exists(expr),
            SelectItem::Function { function, .. } => function.expressions().any(has_exists),
            SelectItem::WindowFunction { function, .. } => {
                function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(&function.partition_by)
                    .any(has_exists)
                    || function
                        .order_by
                        .iter()
                        .any(|order| has_exists(&order.expr))
            }
            _ => false,
        })
}

fn has_alias(source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased { .. } => true,
        QuerySource::Join { left, right, .. } => has_alias(left) || has_alias(right),
        _ => false,
    }
}

fn base_identity(source: &QuerySource, catalog: &Catalog) -> bool {
    let QuerySource::Collection(name) = source else {
        return false;
    };
    catalog.get_schema(name).is_some()
        && catalog.get_view(name).is_none()
        && catalog.get_materialized_projection(name).is_none()
        && crate::catalog::virtual_views::schema(name).is_none()
}

fn reject_physical_identity(
    name: &str,
    spaces: &[Namespace],
    outer_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    let Ok(path) = ColumnIdentifierPath::parse(name) else {
        return Ok(());
    };
    let key = path.field_lookup_key();
    if key != "id" && key != "_id" {
        return Ok(());
    }
    if !path.is_qualified() && outer_fields.contains(&path.lookup_key()) {
        return Ok(());
    }
    let qualifier = path.namespace_qualifier();
    let owns_reserved = spaces.iter().any(|space| {
        qualifier
            .as_deref()
            .is_none_or(|qualifier| space.name == qualifier || space.qualifier == qualifier)
            && space.reserved_identity
    });
    let exposed = spaces
        .iter()
        .filter(|space| {
            qualifier
                .as_deref()
                .is_none_or(|qualifier| space.name == qualifier || space.qualifier == qualifier)
        })
        .any(|space| space.fields.iter().any(|(visible, _)| visible == &key));
    let carries_only_underscore = key == "id"
        && spaces
            .iter()
            .filter(|space| {
                qualifier
                    .as_deref()
                    .is_none_or(|qualifier| space.name == qualifier || space.qualifier == qualifier)
            })
            .any(|space| space.fields.iter().any(|(visible, _)| visible == "_id"));
    if !exposed && (owns_reserved || carries_only_underscore) {
        return Err(CassieError::UndefinedColumn(name.to_owned()));
    }
    Ok(())
}

fn mentions_physical_identity(select: &SelectStatement) -> bool {
    let mentions = |expr: &Expr| {
        expr.any_descendant_or_self(&mut |expr| {
            matches!(expr, Expr::Column(name)
            if ColumnIdentifierPath::parse(name).is_ok_and(|path| {
                matches!(path.field_lookup_key().as_str(), "id" | "_id")
            }))
        })
    };
    select.projection.iter().any(|item| match item {
        SelectItem::Column { name, .. } => ColumnIdentifierPath::parse(name)
            .is_ok_and(|path| matches!(path.field_lookup_key().as_str(), "id" | "_id")),
        SelectItem::Expr { expr, .. } => mentions(expr),
        SelectItem::Function { function, .. } => function.expressions().any(mentions),
        SelectItem::WindowFunction { function, .. } => {
            function
                .args
                .iter()
                .chain(function.filter.as_deref())
                .chain(&function.partition_by)
                .any(mentions)
                || function.order_by.iter().any(|order| mentions(&order.expr))
        }
        SelectItem::Wildcard => false,
    }) || select
        .filter
        .iter()
        .chain(&select.having)
        .chain(&select.group_by)
        .chain(&select.distinct_on)
        .chain(select.order.iter().map(|order| &order.expr))
        .chain(&select.limit)
        .chain(&select.offset)
        .any(mentions)
}

fn reject_select_physical_identity(
    select: &SelectStatement,
    spaces: &[Namespace],
    lateral_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    let output = super::collect_projection_aliases(select);
    for item in &select.projection {
        match item {
            SelectItem::Column { name, .. } => {
                reject_physical_identity(name, spaces, lateral_fields)?;
            }
            SelectItem::Expr { expr, .. } => {
                reject_expr_physical_identity(expr, spaces, lateral_fields)?;
            }
            SelectItem::Function { function, .. } => {
                for expr in function.expressions() {
                    reject_expr_physical_identity(expr, spaces, lateral_fields)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(&function.partition_by)
                    .chain(function.order_by.iter().map(|order| &order.expr))
                {
                    reject_expr_physical_identity(expr, spaces, lateral_fields)?;
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expr in select.filter.iter().chain(&select.having) {
        reject_expr_physical_identity(expr, spaces, lateral_fields)?;
    }
    for expr in select.group_by.iter().chain(&select.distinct_on) {
        let is_output = matches!(expr, Expr::Column(name)
            if output.contains(&ColumnIdentifierPath::reference_field_key(name)));
        if !is_output {
            reject_expr_physical_identity(expr, spaces, lateral_fields)?;
        }
    }
    for expr in select.order.iter().map(|order| &order.expr) {
        let is_output = matches!(expr, Expr::Column(name)
            if output.contains(&ColumnIdentifierPath::reference_field_key(name)));
        if !is_output {
            reject_expr_physical_identity(expr, spaces, lateral_fields)?;
        }
    }
    for expr in select.limit.iter().chain(&select.offset) {
        reject_expr_physical_identity(expr, spaces, lateral_fields)?;
    }
    Ok(())
}

fn reject_expr_physical_identity(
    expr: &Expr,
    spaces: &[Namespace],
    lateral_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    if expr.subquery_statement().is_some() {
        return Ok(());
    }
    if let Expr::Column(name) = expr {
        reject_physical_identity(name, spaces, lateral_fields)?;
    }
    expr.try_visit_children(|child| reject_expr_physical_identity(child, spaces, lateral_fields))
}

fn replace_hidden_group_outputs(
    select: &mut SelectStatement,
    spaces: &[Namespace],
    lateral_fields: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    for group in &mut select.group_by {
        let Expr::Column(name) = group else {
            continue;
        };
        if ColumnIdentifierPath::parse(name).is_ok_and(|path| path.is_qualified())
            || reject_physical_identity(name, spaces, lateral_fields).is_ok()
        {
            continue;
        }
        let key = ColumnIdentifierPath::reference_field_key(name);
        let mut matching = select.projection.iter().filter(|item| {
            super::order_positions::alias_of(item)
                .is_some_and(|alias| ColumnIdentifierPath::stored_field_key(alias) == key)
        });
        let Some(item) = matching.next() else {
            continue;
        };
        if matching.next().is_some() {
            return Err(CassieError::AmbiguousColumn(name.clone()));
        }
        *group = match item {
            SelectItem::Column { name, .. } => Expr::Column(name.clone()),
            SelectItem::Expr { expr, .. } => expr.clone(),
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::WindowFunction { .. } => {
                return Err(CassieError::Unsupported(
                    "a window output cannot be used in GROUP BY".into(),
                ));
            }
            SelectItem::Wildcard => unreachable!("a wildcard has no output alias"),
        };
    }
    Ok(())
}

#[path = "alias_nested.rs"]
mod nested;
#[path = "order_output_names.rs"]
pub(super) mod order_outputs;
#[path = "relation_row.rs"]
mod relation_row;
#[path = "alias_scope.rs"]
mod scope;
#[path = "join_star.rs"]
mod star;

#[path = "join_using.rs"]
pub(super) mod join_using;
pub(super) fn allocate_scope(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    scope::allocate(select, catalog, scope)
}

/// Lower the existing lateral source's qualified references to its left scope.
pub(super) fn lower_lateral(
    left: &QuerySource,
    right: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    if !has_alias(left) {
        return Ok(());
    }
    let mut spaces = Vec::new();
    namespaces(left, catalog, scope, &mut spaces)?;
    match right {
        QuerySource::Aliased { source, .. } => lower_lateral(left, source, catalog, scope)?,
        QuerySource::Subquery {
            select,
            lateral: true,
            ..
        } => nested::query(select, &spaces)?,
        QuerySource::TableFunction {
            function,
            lateral: true,
            form,
            ..
        } => {
            for expr in function.expressions_mut() {
                rewrite(expr, &spaces, false)?;
            }
            if let Some(table) = form.as_deref_mut().and_then(|form| form.graph_table_mut()) {
                lower_graph_references(table, &spaces)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Lowers the outer-row references of a `GRAPH_TABLE`. Its own pattern variables shadow any
/// outer relation of the same name, so references they own stay as written.
fn lower_graph_references(
    table: &mut crate::sql::ast::GraphTable,
    spaces: &[Namespace],
) -> Result<(), CassieError> {
    let owned = table
        .variable_names()
        .map(str::to_owned)
        .collect::<std::collections::HashSet<_>>();
    table
        .expressions_mut()
        .try_for_each(|expr| lower_graph_expression(expr, spaces, &owned))
}

fn lower_graph_expression(
    expr: &mut Expr,
    spaces: &[Namespace],
    owned: &std::collections::HashSet<String>,
) -> Result<(), CassieError> {
    if let Expr::Column(name) = expr {
        let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
        let variable = if path.is_qualified() {
            path.namespace_qualifier()
        } else {
            Some(path.final_name().to_owned())
        };
        if variable.is_none_or(|variable| !owned.contains(&variable)) {
            *name = reference(name, spaces, false)?;
        }
        return Ok(());
    }
    expr.try_visit_children_mut(|child| lower_graph_expression(child, spaces, owned))
}

/// Keep a source namespace when physical lowering would erase ORDER provenance.
fn qualified_order_collision(
    select: &SelectStatement,
    spaces: &[Namespace],
    output_aliases: &super::HashSet<String>,
) -> bool {
    select.order.iter().any(|order| {
        let Expr::Column(name) = &order.expr else {
            return false;
        };
        ColumnIdentifierPath::parse(name).is_ok_and(|path| path.is_qualified())
            && reference(name, spaces, true).is_ok_and(|physical| {
                output_aliases.contains(&ColumnIdentifierPath::reference_field_key(&physical))
            })
    })
}

/// Whether a relation of `spaces` has its own `id` column, which hides the
/// row identities from `*`. The `id` of a derived table counts as its own.
fn declares_id(spaces: &[Namespace]) -> bool {
    spaces.iter().any(|space| {
        space.fields.iter().any(|(_, physical)| {
            (physical == "_id" && !space.reserved_identity)
                || ColumnIdentifierPath::parse(physical)
                    .is_ok_and(|path| path.final_name().eq_ignore_ascii_case("id"))
        })
    })
}

fn expand_wildcard(
    projection: &mut Vec<SelectItem>,
    spaces: &[Namespace],
    single: bool,
    _has_declared_id: bool,
) {
    use std::collections::HashMap;

    for space in spaces {
        let mut widths = HashMap::new();
        for (_, physical) in &space.fields {
            *widths.entry(physical.as_str()).or_insert(0usize) += 1;
        }
        let mut positions = HashMap::new();
        for (visible, physical) in &space.fields {
            let name = if single {
                physical.clone()
            } else {
                format!("{}.{}", space.qualifier, physical)
            };
            let name = if widths.get(physical.as_str()).copied().unwrap_or(0) > 1 {
                let position = positions.entry(physical.as_str()).or_insert(0usize);
                let bound = crate::sql::projection_slot::encode(&name, *position);
                *position += 1;
                bound
            } else {
                name
            };
            projection.push(SelectItem::Column {
                name,
                alias: Some(
                    ColumnIdentifierPath::parse(visible)
                        .map_or_else(|_| visible.clone(), |path| path.declared_name()),
                ),
            });
        }
    }
}

fn qualified_wildcard_name(item: &SelectItem) -> Option<&str> {
    match item {
        SelectItem::Column { name, .. } if ColumnIdentifierPath::is_qualified_wildcard(name) => {
            Some(name)
        }
        _ => None,
    }
}

fn expand_wildcard_item(
    item: &SelectItem,
    projection: &mut Vec<SelectItem>,
    spaces: &[Namespace],
    single: bool,
    has_declared_id: bool,
) -> Result<bool, CassieError> {
    if matches!(item, SelectItem::Wildcard) {
        expand_wildcard(projection, spaces, single, has_declared_id);
        return Ok(true);
    }
    let Some(name) = qualified_wildcard_name(item) else {
        return Ok(false);
    };
    let namespace = qualified_wildcard_namespace(name, spaces)?;
    expand_wildcard(
        projection,
        std::slice::from_ref(namespace),
        single,
        has_declared_id,
    );
    Ok(true)
}

/// Spells out each `*` in the list of the bound `select` as the columns it
/// stands for.
pub(super) fn expand_star(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    if !select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return Ok(());
    }
    let mut spaces = Vec::new();
    namespaces(&select.source, catalog, scope, &mut spaces)?;
    if spaces.is_empty() {
        return Ok(());
    }
    let has_declared_id = declares_id(&spaces);
    let mut projection = Vec::new();
    for item in std::mem::take(&mut select.projection) {
        if matches!(item, SelectItem::Wildcard) {
            // Qualified names, as `relation.*` binds them.
            expand_wildcard(&mut projection, &spaces, false, has_declared_id);
        } else {
            projection.push(item);
        }
    }
    select.projection = projection;
    Ok(())
}

pub(super) fn qualified_wildcard_projection_items(
    name: &str,
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<SelectItem>, CassieError> {
    let mut spaces = Vec::new();
    namespaces(source, catalog, scope, &mut spaces)?;
    let namespace = qualified_wildcard_namespace(name, &spaces)?;
    let has_declared_id = declares_id(&spaces);
    let mut projection = Vec::new();
    expand_wildcard(
        &mut projection,
        std::slice::from_ref(namespace),
        false,
        has_declared_id,
    );
    Ok(projection)
}

pub(super) fn subquery_names(
    select: &SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<String>, CassieError> {
    let schemas = scope
        .iter()
        .map(|(name, binding)| {
            (
                name.clone(),
                crate::types::Schema {
                    fields: binding.row_fields.clone(),
                },
            )
        })
        .collect();
    Ok(
        super::inference::infer_select_schema_with_ctes(select, catalog, &schemas)?
            .fields
            .into_iter()
            .map(|field| field.name)
            .collect(),
    )
}
