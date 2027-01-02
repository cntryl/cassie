//! Views whose definition casts to a domain (#828).
//!
//! A view stores its definition as SQL text, so its dependency on a domain is
//! found by parsing that text and watching which type names it resolves.
//! `DROP DOMAIN` reports or cascades to those views, and `ALTER DOMAIN ...
//! RENAME TO` / `SET SCHEMA` renames the references so the views keep working.

use std::cell::Cell;
use std::rc::Rc;

use super::{Cassie, QueryError};
use crate::catalog::{
    parse_name, relation_database_name, DomainTypeMeta, ParsedName, ViewMeta, DEFAULT_SCHEMA,
};
use crate::sql::ast::{ParsedStatement, QueryStatement};
use crate::sql::{parse_statement_in_catalog, parse_statement_watching_domains};
use cassie_binder::BindingContext;
use cassie_catalog::object_identity::quote_identifier;
use cassie_ddl::domain_view_text::rewrite_cast_targets;

/// Stored names without a database part belong to the instance default database.
pub(super) fn view_database(cassie: &Cassie, view: &ViewMeta) -> String {
    relation_database_name(&view.name).unwrap_or_else(|| cassie.default_database.clone())
}

/// Whether the type name `raw` can denote `domain`: the same unqualified name,
/// or the same name qualified by the domain's schema (and database).
fn names_domain(raw: &str, domain: &DomainTypeMeta) -> bool {
    let local = domain.local_name();
    match parse_name(raw) {
        Ok(ParsedName::Unqualified(name)) => name.eq_ignore_ascii_case(&local),
        Ok(ParsedName::SchemaQualified { schema, name }) => {
            name.eq_ignore_ascii_case(&local) && schema.eq_ignore_ascii_case(&domain.schema_name())
        }
        Ok(ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        }) => {
            name.eq_ignore_ascii_case(&local)
                && schema.eq_ignore_ascii_case(&domain.schema_name())
                && database.eq_ignore_ascii_case(&domain.database)
        }
        Err(_) => false,
    }
}

/// The context in which the stored query of `view` resolves names: its own
/// database, with the path that the view was created with if its record has one.
pub(super) fn stored_context(cassie: &Cassie, view: &ViewMeta) -> BindingContext {
    let path = if view.function_dependency_search_path.is_empty() {
        vec![DEFAULT_SCHEMA.to_owned()]
    } else {
        view.function_dependency_search_path.clone()
    };
    BindingContext::scoped(view_database(cassie, view), path)
}

/// Parses `query`, a text of the stored `view`, with the types of its database.
pub(super) fn parse_view(cassie: &Cassie, view: &ViewMeta, query: &str) -> Option<ParsedStatement> {
    parse_statement_in_catalog(&cassie.catalog, &stored_context(cassie, view), query).ok()
}

/// Whether the definition of `view` has a type name that denotes `domain`.
fn names_domain_type(cassie: &Cassie, view: &ViewMeta, domain: &DomainTypeMeta) -> bool {
    let named = Rc::new(Cell::new(false));
    let recorded = Rc::clone(&named);
    let watched = domain.clone();
    let _ = parse_statement_watching_domains(
        &cassie.catalog,
        &stored_context(cassie, view),
        &view.query,
        move |inner| {
            Rc::new(move |raw: &str| {
                if names_domain(raw, &watched) {
                    recorded.set(true);
                    return Some(watched.descriptor());
                }
                inner(raw)
            })
        },
    );
    named.get()
}

fn in_database(view: &ViewMeta, database: &str) -> bool {
    relation_database_name(&view.name).is_none_or(|name| name.eq_ignore_ascii_case(database))
}

/// Views of the domain's database whose definition casts to `domain`.
pub(super) fn direct_dependents(cassie: &Cassie, domain: &DomainTypeMeta) -> Vec<ViewMeta> {
    cassie
        .catalog
        .list_views()
        .into_iter()
        .filter(|view| in_database(view, &domain.database))
        .filter(|view| names_domain_type(cassie, view, domain))
        .collect()
}

/// Whether the definition of `view` selects from one of `targets`.
fn selects_from(cassie: &Cassie, view: &ViewMeta, targets: &[ViewMeta]) -> bool {
    let Some(ParsedStatement {
        statement: QueryStatement::Select(select),
        ..
    }) = parse_view(cassie, view, &view.query)
    else {
        return false;
    };
    let names = super::view_dependents::DefinitionNames::new(cassie, view);
    crate::sql::binder::select_referenced_relations(&select)
        .iter()
        .filter_map(|written| names.relation(written))
        .any(|relation| targets.iter().any(|target| target.name == relation))
}

/// The views a cascade removes with `domain`: those that cast to it and,
/// transitively, the views that select from them.
fn cascade_dependents(cassie: &Cassie, domain: &DomainTypeMeta) -> Vec<ViewMeta> {
    let mut dependents = direct_dependents(cassie, domain);
    if dependents.is_empty() {
        return dependents;
    }
    loop {
        let next = cassie
            .catalog
            .list_views()
            .into_iter()
            .filter(|view| in_database(view, &domain.database))
            .filter(|view| dependents.iter().all(|known| known.name != view.name))
            .find(|view| selects_from(cassie, view, &dependents));
        match next {
            Some(view) => dependents.push(view),
            None => return dependents,
        }
    }
}

/// `DROP ... CASCADE`: removes every view that depends on `domain`.
pub(super) fn drop_dependent_views(
    cassie: &Cassie,
    domain: &DomainTypeMeta,
) -> Result<(), QueryError> {
    for view in cascade_dependents(cassie, domain) {
        super::stored_views::forget(cassie, &view.name)?;
    }
    Ok(())
}

/// The dependent views of `previous` with every cast to it renamed to
/// `updated`, schema-qualified so the reference does not depend on the search
/// path.
pub(super) fn renamed_views(
    cassie: &Cassie,
    previous: &DomainTypeMeta,
    updated: &DomainTypeMeta,
) -> Vec<ViewMeta> {
    let replacement = format!(
        "{}.{}",
        quote_identifier(&updated.schema_name()),
        quote_identifier(&updated.local_name())
    );
    direct_dependents(cassie, previous)
        .into_iter()
        .filter_map(|mut view| {
            let query = rewrite_cast_targets(&view.query, &|name: &str| {
                names_domain(name, previous).then(|| replacement.clone())
            })?;
            view.query = query;
            Some(view)
        })
        .collect()
}

/// Persists and publishes rewritten view definitions.
pub(super) fn publish_views(cassie: &Cassie, views: Vec<ViewMeta>) -> Result<(), QueryError> {
    for view in views {
        cassie.midge.put_view(&view).map_err(QueryError::from)?;
        cassie.catalog.register_view(view);
    }
    Ok(())
}
