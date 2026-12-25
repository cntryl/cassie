use std::collections::HashSet;

use super::{BindingContext, Catalog};
use crate::sql::ast::{
    CommonTableExpression, CteQuery, IdentifierPath, ParsedStatement, QuerySource, QueryStatement,
    SelectStatement,
};
use cassie_runtime::CassieError;

/// Which resolved relation paths replace the written ones: the written path
/// and the resolved one.
type Keeps = fn(&IdentifierPath, &IdentifierPath) -> bool;

pub(in crate::sql::binder) fn resolve_nested_sources(
    select: &mut SelectStatement,
    outer: &HashSet<String>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let mut names = outer.clone();
    for cte in &mut select.ctes {
        resolve_nested_cte_sources(cte, &names, catalog, context)?;
        names.insert(cte.name.clone());
    }
    resolve_nested_source(&mut select.source, &names, catalog, context)?;
    if let Some(set) = &mut select.set {
        resolve_nested_sources(&mut set.right, &names, catalog, context)?;
    }
    Ok(())
}

pub(in crate::sql::binder) fn resolve_nested_cte_sources(
    cte: &mut CommonTableExpression,
    names: &HashSet<String>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match &mut cte.query {
        CteQuery::Simple(statement) => {
            resolve_nested_statement_sources(statement, names, catalog, context)
        }
        CteQuery::Recursive {
            base, recursive, ..
        } => {
            resolve_nested_statement_sources(base, names, catalog, context)?;
            let mut recursive_names = names.clone();
            recursive_names.insert(cte.name.clone());
            resolve_nested_statement_sources(recursive, &recursive_names, catalog, context)
        }
    }
}

fn resolve_nested_statement_sources(
    statement: &mut ParsedStatement,
    names: &HashSet<String>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if let QueryStatement::Select(select) = &mut statement.statement {
        resolve_nested_sources(select, names, catalog, context)?;
    }
    Ok(())
}

pub(in crate::sql::binder) fn resolve_nested_source(
    source: &mut QuerySource,
    names: &HashSet<String>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            resolve_nested_source(source, names, catalog, context)?;
        }
        QuerySource::Collection(name) => {
            if let Some(local) = crate::sql::cte_identity::reference_name(name)
                .filter(|local| names.contains(*local))
            {
                *source = QuerySource::Cte(local.to_owned());
            } else if !(name.components().len() == 3
                && name.components()[0]
                    .value()
                    .eq_ignore_ascii_case(&context.database)
                && catalog.relation_exists(name))
            {
                match super::super::resolve_relation_path(name, catalog, context) {
                    Ok(resolved) => {
                        *name = crate::sql::ast::IdentifierPath::parse(&resolved)
                            .map_err(CassieError::Planner)?;
                    }
                    Err(error) => {
                        *source = super::super::sequence_relations::source_or(
                            error,
                            name,
                            catalog,
                            &super::super::CteScope::default(),
                            context,
                        )?;
                    }
                }
            }
        }
        QuerySource::Subquery { select, .. } => {
            resolve_nested_sources(select, names, catalog, context)?;
        }
        QuerySource::Join { left, right, .. } => {
            resolve_nested_source(left, names, catalog, context)?;
            resolve_nested_source(right, names, catalog, context)?;
        }
        QuerySource::Cte(_)
        | QuerySource::Values { .. }
        | QuerySource::SingleRow
        | QuerySource::TableFunction { .. } => {}
    }
    Ok(())
}

/// Copy canonical virtual-view paths without persisting context-scoped table names.
pub(super) fn retain_resolved_virtual_views(
    original: &mut SelectStatement,
    resolved: &SelectStatement,
) {
    retain_select(original, resolved, |_, resolved| {
        crate::catalog::virtual_views::schema(resolved.as_str()).is_some()
    });
}

/// Copy the resolved path of each table of a joined source, so that what types
/// the written source later reads the same tables. A name that needs quotes
/// keeps its spelling, which the joined qualifiers depend on.
pub(in crate::sql::binder) fn retain_resolved_relations(
    original: &mut QuerySource,
    resolved: &QuerySource,
) {
    retain_source(original, resolved, |written, _| {
        written.components().iter().all(|component| {
            crate::catalog::canonical_identifier_component(component.value()) == component.value()
        })
    });
}

fn retain_statement(original: &mut ParsedStatement, resolved: &ParsedStatement, keeps: Keeps) {
    if let (QueryStatement::Select(original), QueryStatement::Select(resolved)) =
        (&mut original.statement, &resolved.statement)
    {
        retain_select(original, resolved, keeps);
    }
}

fn retain_select(original: &mut SelectStatement, resolved: &SelectStatement, keeps: Keeps) {
    retain_source(&mut original.source, &resolved.source, keeps);
    for (original_cte, resolved_cte) in original.ctes.iter_mut().zip(&resolved.ctes) {
        match (&mut original_cte.query, &resolved_cte.query) {
            (CteQuery::Simple(original), CteQuery::Simple(resolved)) => {
                retain_statement(original, resolved, keeps);
            }
            (
                CteQuery::Recursive {
                    base: original_base,
                    recursive: original_recursive,
                    ..
                },
                CteQuery::Recursive {
                    base: resolved_base,
                    recursive: resolved_recursive,
                    ..
                },
            ) => {
                retain_statement(original_base, resolved_base, keeps);
                retain_statement(original_recursive, resolved_recursive, keeps);
            }
            _ => {}
        }
    }
    if let (Some(original_set), Some(resolved_set)) = (&mut original.set, &resolved.set) {
        retain_select(&mut original_set.right, &resolved_set.right, keeps);
    }
}

fn retain_source(original: &mut QuerySource, resolved: &QuerySource, keeps: Keeps) {
    match (original, resolved) {
        (QuerySource::Collection(original), QuerySource::Collection(resolved))
            if keeps(original, resolved) =>
        {
            *original = resolved.clone();
        }
        (
            QuerySource::Aliased {
                source: original, ..
            },
            QuerySource::Aliased {
                source: resolved, ..
            },
        )
        | (
            QuerySource::TableSample {
                source: original, ..
            },
            QuerySource::TableSample {
                source: resolved, ..
            },
        ) => retain_source(original, resolved, keeps),
        (
            QuerySource::Subquery {
                select: original, ..
            },
            QuerySource::Subquery {
                select: resolved, ..
            },
        ) => retain_select(original, resolved, keeps),
        (
            QuerySource::Join {
                left: original_left,
                right: original_right,
                ..
            },
            QuerySource::Join {
                left: resolved_left,
                right: resolved_right,
                ..
            },
        ) => {
            retain_source(original_left, resolved_left, keeps);
            retain_source(original_right, resolved_right, keeps);
        }
        _ => {}
    }
}
