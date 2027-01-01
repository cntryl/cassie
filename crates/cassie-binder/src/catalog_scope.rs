//! Catalog-scoped parsing for re-parses that run during binding or planning.
//!
//! The SQL parser is context free: a composite, row-type or domain name only
//! parses while a type scope and a domain scope are installed. Session entry
//! points install them in `Cassie::parse_statement_for_session`; code that
//! re-parses stored or nested SQL text (view bodies, projection queries,
//! dependency scans) uses [`parse_statement_in_catalog`] so those names keep
//! resolving against the catalog and search path the caller already holds.
//!
//! All three resolvers share one search-path walk
//! ([`Catalog::resolve_user_type`]): an unqualified name denotes the type in
//! the first schema that holds any user type of that name, whatever its kind.

use cassie_catalog::LookupScope;
use std::rc::Rc;

use crate::ast::ParsedStatement;
use crate::parser::{parse_statement, with_domain_scope, with_enum_scope, with_type_scope};
use crate::parser::{DomainResolver, EnumResolver, SqlError, TypeResolver};
use crate::BindingContext;
use cassie_catalog::catalog::Catalog;
use cassie_catalog::user_types::{resolve_user_type, UserType};
use cassie_core::types::{CompositeRef, DomainRef, EnumRef};

fn search_order(context: LookupScope<'_>) -> Vec<String> {
    context
        .relation_search_order()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn type_resolver(catalog: &Catalog, context: LookupScope<'_>) -> TypeResolver {
    let catalog = catalog.clone();
    let database = context.database.to_owned();
    let order = search_order(context);
    Rc::new(move |raw: &str| -> Option<CompositeRef> {
        let order = order.iter().map(String::as_str).collect::<Vec<_>>();
        match resolve_user_type(&catalog, &database, &order, raw)? {
            UserType::Composite(metadata) => Some(metadata.descriptor()),
            UserType::RowType(descriptor) => Some(descriptor),
            UserType::Enum(_) | UserType::Domain(_) => None,
        }
    })
}

fn domain_resolver(catalog: &Catalog, context: LookupScope<'_>) -> DomainResolver {
    let catalog = catalog.clone();
    let database = context.database.to_owned();
    let order = search_order(context);
    Rc::new(move |raw: &str| -> Option<DomainRef> {
        let order = order.iter().map(String::as_str).collect::<Vec<_>>();
        match resolve_user_type(&catalog, &database, &order, raw)? {
            UserType::Domain(metadata) => Some(metadata.descriptor()),
            _ => None,
        }
    })
}

fn enum_resolver(catalog: &Catalog, context: LookupScope<'_>) -> EnumResolver {
    let catalog = catalog.clone();
    let database = context.database.to_owned();
    let order = search_order(context);
    Rc::new(move |raw: &str| -> Option<EnumRef> {
        let order = order.iter().map(String::as_str).collect::<Vec<_>>();
        match resolve_user_type(&catalog, &database, &order, raw)? {
            UserType::Enum(metadata) => Some(metadata.descriptor()),
            _ => None,
        }
    })
}

/// Parses `sql` with the composite, row-type, domain and enum names visible in
/// `catalog` through `context`'s search path in scope.
///
/// # Errors
///
/// Returns the parser's [`SqlError`] when `sql` is not valid.
pub fn parse_statement_in_catalog(
    catalog: &Catalog,
    context: &BindingContext,
    sql: &str,
) -> Result<ParsedStatement, SqlError> {
    if !catalog.has_composite_types()
        && !catalog.has_collections()
        && !catalog.has_domain_types()
        && !catalog.has_enum_types()
    {
        return parse_statement(sql);
    }
    parse_statement_watching_domains(catalog, context, sql, |domains| domains)
}

/// [`parse_statement_in_catalog`] with the domain names resolved by what `watch`
/// makes of the usual resolver.
///
/// # Errors
///
/// Returns the parser's [`SqlError`] when `sql` is not valid.
pub fn parse_statement_watching_domains(
    catalog: &Catalog,
    context: &BindingContext,
    sql: &str,
    watch: impl FnOnce(DomainResolver) -> DomainResolver,
) -> Result<ParsedStatement, SqlError> {
    let domains = watch(domain_resolver(catalog, context.lookup_scope()));
    with_types(catalog, context, domains, || parse_statement(sql))
}

/// Runs `parse` with the types of `catalog` that `context` finds in scope.
pub fn with_catalog_types<T>(
    catalog: &Catalog,
    context: &BindingContext,
    parse: impl FnOnce() -> T,
) -> T {
    let domains = domain_resolver(catalog, context.lookup_scope());
    with_types(catalog, context, domains, parse)
}

fn with_types<T>(
    catalog: &Catalog,
    context: &BindingContext,
    domains: DomainResolver,
    parse: impl FnOnce() -> T,
) -> T {
    let context = context.lookup_scope();
    let types = type_resolver(catalog, context);
    let enums = enum_resolver(catalog, context);
    with_enum_scope(enums, || {
        with_domain_scope(domains, || with_type_scope(types, parse))
    })
}
