use crate::catalog::{
    canonical_identifier_component, canonical_relation_name, canonical_schema_name,
    is_system_schema, parse_name, Catalog, ParsedName, DEFAULT_SCHEMA,
};
use crate::sql::ast::IdentifierPath;
use cassie_binder::BindingContext;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
/// The schemas in which names resolve. A path that names no existing schema
/// still finds `pg_catalog`, which every path searches.
pub(crate) fn effective_search_path(
    catalog: &Catalog,
    database: &str,
    user: &str,
    entries: &[String],
) -> Vec<String> {
    let mut path = existing_schemas(catalog, database, user, entries);
    if path.is_empty() {
        path.push(crate::catalog::PG_CATALOG_SCHEMA.to_owned());
    }
    path
}

/// The schemas that a written search path names and that exist.
pub(crate) fn existing_schemas(
    catalog: &Catalog,
    database: &str,
    user: &str,
    entries: &[String],
) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            if entry == crate::app::USER_SEARCH_PATH_ENTRY {
                user
            } else {
                entry.as_str()
            }
        })
        .filter(|schema| {
            is_system_schema(schema)
                || schema.eq_ignore_ascii_case(DEFAULT_SCHEMA)
                || catalog.namespace_exists(&canonical_schema_name(database, schema))
        })
        .map(str::to_owned)
        .collect()
}

/// # Errors
///
/// Returns an error when the relation reference is malformed or cross-database.
pub fn normalize_relation_name(raw: &str, context: &BindingContext) -> Result<String, CassieError> {
    let path = IdentifierPath::parse(raw).map_err(CassieError::Planner)?;
    normalize_relation_path(&path, context)
}

/// Normalizes a relation path without flattening its identifier components.
///
/// # Errors
///
/// Returns an error when the relation reference is malformed or cross-database.
pub fn normalize_relation_path(
    path: &IdentifierPath,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let parsed = own_temporary_name(path.parsed_name().map_err(CassieError::Planner)?, context)?;
    if !context.scopes_database_objects() {
        return match parsed {
            ParsedName::Unqualified(name) if requires_escaped_component(&name) => Ok(
                canonical_relation_name(&context.database, context.current_schema(), &name),
            ),
            ParsedName::Unqualified(name) => Ok(name),
            ParsedName::SchemaQualified { schema, name } => {
                if requires_escaped_component(&schema) || requires_escaped_component(&name) {
                    Ok(canonical_relation_name(&context.database, &schema, &name))
                } else {
                    Ok(canonical_schema_name(&schema, &name))
                }
            }
            ParsedName::DatabaseQualified { .. } => Err(CassieError::Unsupported(
                "cross-database relation references are not supported".to_string(),
            )),
        };
    }

    match parsed {
        ParsedName::Unqualified(name) => Ok(canonical_relation_name(
            &context.database,
            context.current_schema(),
            &name,
        )),
        ParsedName::SchemaQualified { schema, name } => {
            if is_system_schema(&schema) {
                return Ok(canonical_schema_name(&schema, &name));
            }
            Ok(canonical_relation_name(&context.database, &schema, &name))
        }
        ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } if database == context.database => {
            if is_system_schema(&schema) {
                return Ok(canonical_schema_name(&schema, &name));
            }
            Ok(canonical_relation_name(&database, &schema, &name))
        }
        ParsedName::DatabaseQualified { .. } => Err(CassieError::Unsupported(
            "cross-database relation references are not supported".to_string(),
        )),
    }
}

/// Reads `pg_temp` as the schema of the session's temporary tables and refuses the
/// one of another session.
fn own_temporary_name(
    mut parsed: ParsedName,
    context: &BindingContext,
) -> Result<ParsedName, CassieError> {
    if let ParsedName::SchemaQualified { schema, .. }
    | ParsedName::DatabaseQualified { schema, .. } = &mut parsed
    {
        if schema == "pg_temp" {
            let own = context.lookup_scope().named_schema("pg_temp");
            own.clone_into(schema);
        }
        if let Some(own) = &context.temporary_schema {
            if schema == "pg_temp" {
                schema.clone_from(own);
            } else if crate::catalog::is_temporary_schema(schema) && schema != own {
                return Err(CassieError::Unsupported(
                    "cannot access temporary tables of other sessions".to_owned(),
                ));
            }
        }
    }
    Ok(parsed)
}

fn requires_escaped_component(name: &str) -> bool {
    crate::catalog::canonical_identifier_component(name) != name
}

/// Normalizes the name of a relation or routine being created or renamed.
///
/// # Errors
///
/// Returns `InsufficientPrivilege` when the target lands in a system schema,
/// explicitly or through `search_path`, because system schemas are not scoped
/// to a database; `CatalogObjectNotFound` (SQLSTATE `3F000`) when the target
/// schema does not exist; otherwise as [`normalize_relation_name`].
pub fn normalize_new_relation_name(
    raw: &str,
    context: &BindingContext,
    catalog: &Catalog,
) -> Result<String, CassieError> {
    let path = IdentifierPath::parse(raw).map_err(CassieError::Planner)?;
    normalize_new_relation_path(&path, context, catalog)
}

/// Normalizes a new relation path and verifies its target schema.
///
/// # Errors
///
/// Returns `InsufficientPrivilege` for system schemas, or a catalog error when
/// the target schema does not exist.
pub fn normalize_new_relation_path(
    path: &IdentifierPath,
    context: &BindingContext,
    catalog: &Catalog,
) -> Result<String, CassieError> {
    let parsed = path.parsed_name().map_err(CassieError::Planner)?;
    let target_schema = match &parsed {
        ParsedName::Unqualified(_) => Some(creation_schema(context)?.to_string()),
        ParsedName::SchemaQualified { schema, .. }
        | ParsedName::DatabaseQualified { schema, .. } => Some(schema.clone()),
    };
    if target_schema.is_some_and(|schema| is_system_schema(&schema)) {
        return Err(CassieError::InsufficientPrivilege);
    }
    let reserved = match &parsed {
        ParsedName::Unqualified(_) => {
            catalog.is_reserved_graph_schema(&context.database, context.current_schema())
        }
        ParsedName::SchemaQualified { schema, .. } => {
            catalog.is_reserved_graph_schema(&context.database, schema)
        }
        ParsedName::DatabaseQualified {
            database, schema, ..
        } => catalog.is_reserved_graph_schema(database, schema),
    };
    if reserved {
        return Err(crate::catalog::graph_schema::reserved_schema_error(
            "create an object",
        ));
    }
    let name = normalize_relation_path(path, context)?;
    require_existing_schema(&name, catalog)?;
    Ok(name)
}

/// The schema that a new object without a schema goes to.
///
/// # Errors
///
/// Returns SQLSTATE `3F000` when the search path names no existing schema.
pub(crate) fn creation_schema(context: &BindingContext) -> Result<&str, CassieError> {
    context.creation_schema().ok_or_else(|| {
        CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
            "3F000",
            "no schema has been selected to create in".to_owned(),
        )))
    })
}

/// Refuses to place a new object in a schema that does not exist, so every
/// stored object stays reachable through `search_path` and removable by
/// `DROP SCHEMA`. `public` always exists.
fn require_existing_schema(name: &str, catalog: &Catalog) -> Result<(), CassieError> {
    let Some(database) = crate::catalog::relation_database_name(name) else {
        return Ok(());
    };
    let schema = crate::catalog::relation_schema_name(name);
    if schema.eq_ignore_ascii_case(DEFAULT_SCHEMA) || is_system_schema(&schema) {
        return Ok(());
    }
    let namespace = canonical_schema_name(&database, &schema);
    if catalog.namespace_exists(&namespace) {
        Ok(())
    } else {
        Err(CassieError::CatalogObjectNotFound {
            kind: CatalogObjectKind::Schema,
            name: namespace,
        })
    }
}

/// Resolves an existing named catalog object through `search_path`, falling
/// back to [`normalize_relation_name`] when no schema holds a match so the
/// caller can preserve not-found and `IF EXISTS` handling.
///
/// # Errors
///
/// Returns an error when the reference is malformed or cross-database.
pub fn resolve_existing_name(
    raw: &str,
    context: &BindingContext,
    exists: impl Fn(&str) -> bool,
) -> Result<String, CassieError> {
    if context.scopes_database_objects() {
        if let ParsedName::Unqualified(name) = parse_name(raw).map_err(CassieError::Planner)? {
            for schema in context.relation_search_order() {
                let candidate = if is_system_schema(schema) {
                    format!("{schema}.{name}")
                } else {
                    canonical_relation_name(&context.database, schema, &name)
                };
                if exists(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    normalize_relation_name(raw, context)
}

/// # Errors
///
/// Returns an error when the schema reference is malformed or cross-database.
pub fn normalize_schema_name(raw: &str, context: &BindingContext) -> Result<String, CassieError> {
    if !context.scopes_database_objects() {
        return match parse_name(raw).map_err(CassieError::Planner)? {
            ParsedName::Unqualified(schema) => Ok(canonical_identifier_component(&schema)),
            ParsedName::SchemaQualified { schema, name } => Ok(format!(
                "{}.{}",
                canonical_identifier_component(&schema),
                canonical_identifier_component(&name)
            )),
            ParsedName::DatabaseQualified { .. } => Err(CassieError::Unsupported(
                "cross-database schema references are not supported".to_string(),
            )),
        };
    }

    match parse_name(raw).map_err(CassieError::Planner)? {
        ParsedName::Unqualified(schema) => Ok(canonical_schema_name(&context.database, &schema)),
        ParsedName::SchemaQualified { schema, name } => {
            if !schema.eq_ignore_ascii_case(&context.database) {
                return Err(CassieError::Unsupported(
                    "cross-database schema references are not supported".to_string(),
                ));
            }
            Ok(canonical_schema_name(&schema, &name))
        }
        ParsedName::DatabaseQualified { .. } => Err(CassieError::Unsupported(
            "cross-database schema references are not supported".to_string(),
        )),
    }
}

/// # Errors
///
/// Returns an error when the database name is malformed.
pub fn normalize_database_name(raw: &str) -> Result<String, CassieError> {
    match parse_name(raw).map_err(CassieError::Planner)? {
        ParsedName::Unqualified(name) => Ok(name),
        _ => Err(CassieError::Planner(
            "database names cannot be qualified".to_string(),
        )),
    }
}

/// # Errors
///
/// Returns an error when the relation does not exist or uses an unsupported qualifier depth.
pub fn resolve_relation_name(
    raw: &str,
    catalog: &crate::catalog::Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let path = IdentifierPath::parse(raw).map_err(CassieError::Planner)?;
    resolve_relation_path(&path, catalog, context)
}

/// Resolves a relation path after parsing has retained its component
/// boundaries.
///
/// # Errors
///
/// Returns an error when the relation does not exist or uses an unsupported
/// qualifier depth.
pub fn resolve_relation_path(
    path: &IdentifierPath,
    catalog: &crate::catalog::Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    resolve_relation_path_using(path, catalog, context, |name| catalog.relation_exists(name))
}

pub(super) fn resolve_relation_or_sequence_path(
    path: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    resolve_relation_path_using(path, catalog, context, |name| {
        catalog.relation_exists(name) || catalog.sequence_exists(name)
    })
}

fn resolve_relation_path_using(
    path: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
    relation_exists: impl Fn(&str) -> bool,
) -> Result<String, CassieError> {
    let parsed = own_temporary_name(path.parsed_name().map_err(CassieError::Planner)?, context)?;
    let allow_raw_unqualified_fallback = !path
        .local_component()
        .is_some_and(|component| requires_escaped_component(component.value()));
    let resolved = if context.scopes_database_objects() {
        resolve_scoped_relation_name(parsed, &relation_exists, context)?
    } else {
        resolve_unscoped_relation_name(
            parsed,
            &relation_exists,
            context,
            allow_raw_unqualified_fallback,
        )?
    };
    if crate::catalog::virtual_views::schema_exists(&resolved) {
        return Ok(resolved);
    }
    // Resolution matches names without regard to case; hand back the stored
    // name so storage and catalog operations that use exact keys find it. A
    // reference that matches more than one stored relation is ambiguous rather
    // than resolved to an arbitrary one.
    let matches = catalog.matching_relation_names(&resolved);
    if matches.len() > 1 {
        return Err(CassieError::AmbiguousRelation(format!(
            "relation reference '{resolved}' is ambiguous between {}",
            matches.join(", ")
        )));
    }
    Ok(catalog.stored_relation_name(&resolved).unwrap_or(resolved))
}

fn resolve_unscoped_relation_name(
    parsed: ParsedName,
    relation_exists: &impl Fn(&str) -> bool,
    context: &BindingContext,
    allow_raw_unqualified_fallback: bool,
) -> Result<String, CassieError> {
    match parsed {
        ParsedName::Unqualified(name) => {
            for schema in context.relation_search_order() {
                let scoped_candidate = if is_system_schema(schema) {
                    format!("{schema}.{name}")
                } else {
                    canonical_relation_name(&context.database, schema, &name)
                };
                if !context.admits_relation(&name, &scoped_candidate) {
                    continue;
                }
                if relation_exists(&scoped_candidate)
                    || crate::catalog::virtual_views::schema_exists(&scoped_candidate)
                {
                    return Ok(scoped_candidate);
                }
            }
            if allow_raw_unqualified_fallback && relation_exists(&name) {
                return Ok(name);
            }
            for system_schema in ["pg_catalog", "information_schema"] {
                let candidate = format!("{system_schema}.{name}");
                if crate::catalog::virtual_views::schema_exists(&candidate) {
                    return Ok(candidate);
                }
            }
            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name,
            })
        }
        ParsedName::SchemaQualified { schema, name } => {
            let candidate = if is_system_schema(&schema) {
                format!("{schema}.{name}")
            } else {
                canonical_relation_name(&context.database, &schema, &name)
            };
            if relation_exists(&candidate)
                || crate::catalog::virtual_views::schema_exists(&candidate)
            {
                return Ok(candidate);
            }
            let unscoped_candidate = format!("{schema}.{name}");
            if relation_exists(&unscoped_candidate)
                || crate::catalog::virtual_views::schema_exists(&unscoped_candidate)
            {
                return Ok(unscoped_candidate);
            }
            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: candidate,
            })
        }
        ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } => {
            if !database.eq_ignore_ascii_case(&context.database) {
                return Err(CassieError::Unsupported(
                    "cross-database relation references are not supported".to_string(),
                ));
            }
            let candidate = canonical_relation_name(&database, &schema, &name);
            if relation_exists(&candidate)
                || crate::catalog::virtual_views::schema_exists(&candidate)
            {
                return Ok(candidate);
            }
            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: candidate,
            })
        }
    }
}

fn resolve_scoped_relation_name(
    parsed: ParsedName,
    relation_exists: &impl Fn(&str) -> bool,
    context: &BindingContext,
) -> Result<String, CassieError> {
    match parsed {
        ParsedName::Unqualified(name) => {
            for schema in context.relation_search_order() {
                let candidate = if is_system_schema(schema) {
                    format!("{schema}.{name}")
                } else {
                    canonical_relation_name(&context.database, schema, &name)
                };
                if !context.admits_relation(&name, &candidate) {
                    continue;
                }
                if relation_exists(&candidate)
                    || crate::catalog::virtual_views::schema_exists(&candidate)
                {
                    return Ok(candidate);
                }
            }

            for system_schema in ["pg_catalog", "information_schema"] {
                let candidate = format!("{system_schema}.{name}");
                if crate::catalog::virtual_views::schema_exists(&candidate) {
                    return Ok(candidate);
                }
            }

            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name,
            })
        }
        ParsedName::SchemaQualified { schema, name } => {
            let candidate = if is_system_schema(&schema) {
                format!("{schema}.{name}")
            } else {
                canonical_relation_name(&context.database, &schema, &name)
            };
            if relation_exists(&candidate)
                || crate::catalog::virtual_views::schema_exists(&candidate)
            {
                return Ok(candidate);
            }
            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: candidate,
            })
        }
        ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } if database == context.database => resolve_scoped_relation_name(
            ParsedName::SchemaQualified { schema, name },
            relation_exists,
            context,
        ),
        ParsedName::DatabaseQualified { .. } => Err(CassieError::Unsupported(
            "cross-database relation references are not supported".to_string(),
        )),
    }
}

/// # Errors
///
/// Returns an error when the schema does not exist or uses an unsupported qualifier depth.
pub fn resolve_schema_name(
    raw: &str,
    catalog: &crate::catalog::Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    if !context.scopes_database_objects() {
        if let Some(stored) = catalog.stored_namespace_name(raw) {
            return Ok(stored);
        }
    }

    let name = normalize_schema_name(raw, context)?;
    if let Some(stored) = catalog.stored_namespace_name(&name) {
        return Ok(stored);
    }

    Err(CassieError::CatalogObjectNotFound {
        kind: CatalogObjectKind::Schema,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::{resolve_relation_name, BindingContext};
    use crate::catalog::Catalog;
    use crate::types::DataType;
    use cassie_runtime::CassieError;

    fn catalog_with_collections(names: &[&str]) -> Catalog {
        let catalog = Catalog::new();
        for name in names {
            catalog.register_collection(name, vec![("title".to_string(), DataType::Text)]);
        }
        catalog
    }

    #[test]
    fn should_reject_an_unqualified_relation_matching_two_schemas() {
        // Arrange
        let catalog = catalog_with_collections(&["postgres.a.orders", "postgres.b.orders"]);
        let context = BindingContext::unscoped("postgres", vec!["public".to_string()]);

        // Act
        let resolved = resolve_relation_name("orders", &catalog, &context);

        // Assert
        assert!(
            matches!(&resolved, Err(CassieError::AmbiguousRelation(message))
                if message.contains("postgres.a.orders") && message.contains("postgres.b.orders")),
            "ambiguous relation reference was not rejected: {resolved:?}"
        );
    }

    #[test]
    fn should_resolve_an_unqualified_relation_matching_one_schema() {
        // Arrange
        let catalog = catalog_with_collections(&["postgres.a.orders", "postgres.b.invoices"]);
        let context = BindingContext::unscoped("postgres", vec!["public".to_string()]);

        // Act
        let resolved = resolve_relation_name("orders", &catalog, &context);

        // Assert
        assert_eq!(resolved.ok().as_deref(), Some("postgres.a.orders"));
    }

    /// Refs #2068.
    #[test]
    fn should_prefer_temporary_relations_over_stored_system_names() {
        // Arrange
        let catalog = catalog_with_collections(&[
            "postgres.pg_temp_7.orders",
            "pg_catalog.orders",
            "postgres.public.orders",
        ]);
        let temporary =
            BindingContext::scoped("postgres", vec!["pg_temp_7".into(), "public".into()])
                .with_temporary_schema(Some("pg_temp_7"));
        let implicit = BindingContext::scoped("postgres", vec!["public".into()]);
        let explicit =
            BindingContext::scoped("postgres", vec!["public".into(), "pg_catalog".into()]);

        // Act
        let temporary_name = resolve_relation_name("orders", &catalog, &temporary).unwrap();
        let qualified_temp = resolve_relation_name("pg_temp.orders", &catalog, &temporary).unwrap();
        let implicit_name = resolve_relation_name("orders", &catalog, &implicit).unwrap();
        let explicit_name = resolve_relation_name("orders", &catalog, &explicit).unwrap();
        let system_name = resolve_relation_name("PG_Catalog.orders", &catalog, &temporary).unwrap();

        // Assert
        assert_eq!(temporary_name, "postgres.pg_temp_7.orders");
        assert_eq!(qualified_temp, temporary_name);
        assert_eq!(implicit_name, "pg_catalog.orders");
        assert_eq!(explicit_name, "postgres.public.orders");
        assert_eq!(system_name, "pg_catalog.orders");
    }

    /// Refs #2068.
    #[test]
    fn should_keep_quoted_relation_components_within_the_selected_database() {
        // Arrange
        let qualified = r#"postgres.reporting."Order.Rows""#;
        let catalog = catalog_with_collections(&[
            qualified,
            r#"postgres.public."Order.Rows""#,
            r#"tenant.reporting."Order.Rows""#,
        ]);
        let context = BindingContext::scoped("postgres", vec!["reporting".into(), "public".into()]);

        // Act
        let unqualified = resolve_relation_name(r#""Order.Rows""#, &catalog, &context);
        let explicit_schema =
            resolve_relation_name(r#"reporting."Order.Rows""#, &catalog, &context);
        let explicit_database = resolve_relation_name(qualified, &catalog, &context);
        let foreign = resolve_relation_name(r#"tenant.reporting."Order.Rows""#, &catalog, &context);
        let folded = resolve_relation_name(r#""order.rows""#, &catalog, &context);

        // Assert
        assert_eq!(unqualified.ok().as_deref(), Some(qualified));
        assert_eq!(explicit_schema.ok().as_deref(), Some(qualified));
        assert_eq!(explicit_database.ok().as_deref(), Some(qualified));
        assert!(matches!(foreign, Err(CassieError::Unsupported(_))));
        assert!(matches!(
            folded,
            Err(CassieError::CatalogObjectNotFound { .. })
        ));
    }
}
