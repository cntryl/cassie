use std::collections::HashMap;

use crate::catalog::{canonical_identifier_component, parse_name, FunctionMeta, ParsedName};

/// Builds the function names visible in one database and search path.
///
/// The returned map keeps canonical names for qualified references and adds
/// schema-qualified and unqualified aliases only for schemas in the search
/// path. In unscoped mode it preserves the legacy instance-wide catalog view.
#[must_use]
pub fn functions_for_scope(
    functions: &[FunctionMeta],
    database: &str,
    search_path: &[String],
    enforce_database_scope: bool,
) -> HashMap<String, FunctionMeta> {
    let mut visible = HashMap::new();
    let mut scoped = Vec::new();

    for function in functions {
        match parse_name(&function.name) {
            Ok(ParsedName::DatabaseQualified {
                database: function_database,
                schema,
                name,
            }) => {
                if enforce_database_scope && !function_database.eq_ignore_ascii_case(database) {
                    continue;
                }
                let canonical = function.name.to_ascii_lowercase();
                let name = canonical_identifier_component(&name);
                visible.insert(canonical, function.clone());
                visible
                    .entry(format!("{schema}.{name}").to_ascii_lowercase())
                    .or_insert_with(|| function.clone());
                scoped.push((schema, name, function.clone()));
            }
            Ok(ParsedName::SchemaQualified { schema, name }) if !enforce_database_scope => {
                let canonical = function.name.to_ascii_lowercase();
                visible.insert(canonical, function.clone());
                scoped.push((
                    schema,
                    canonical_identifier_component(&name),
                    function.clone(),
                ));
            }
            _ => {
                if !enforce_database_scope {
                    visible.insert(function.name.to_ascii_lowercase(), function.clone());
                }
            }
        }
    }

    if enforce_database_scope {
        for search_schema in search_path {
            for (schema, name, function) in &scoped {
                if schema.eq_ignore_ascii_case(search_schema) {
                    visible
                        .entry(name.to_ascii_lowercase())
                        .or_insert_with(|| function.clone());
                }
            }
        }
    } else {
        for search_schema in search_path {
            for (schema, name, function) in &scoped {
                if schema.eq_ignore_ascii_case(search_schema) {
                    visible
                        .entry(name.to_ascii_lowercase())
                        .or_insert_with(|| function.clone());
                }
            }
        }
        for (_, name, function) in scoped {
            visible.entry(name.to_ascii_lowercase()).or_insert(function);
        }
    }

    // A call of such a function keeps its quotes.
    let quoted: Vec<_> = visible
        .iter()
        .filter_map(|(name, function)| {
            let (schema, local) = name.rsplit_once('.').unwrap_or(("", name));
            let separator = if schema.is_empty() { "" } else { "." };
            cassie_sql::syntax_names::is_syntax_name(local)
                .then(|| (format!("{schema}{separator}\"{local}\""), function.clone()))
        })
        .collect();
    visible.extend(quoted);
    visible
}

/// Builds an instance-local compatibility map limited to one database.
///
/// Maintenance rebuilds do not have a live session search path. They still
/// must not execute functions owned by another database, so this exposes
/// aliases from schemas that contain functions in the requested database.
#[must_use]
pub fn functions_for_database(
    functions: &[FunctionMeta],
    database: &str,
) -> HashMap<String, FunctionMeta> {
    let mut schemas = Vec::new();
    for function in functions {
        if let Ok(ParsedName::DatabaseQualified {
            database: function_database,
            schema,
            ..
        }) = parse_name(&function.name)
        {
            if function_database.eq_ignore_ascii_case(database)
                && !schemas
                    .iter()
                    .any(|known: &String| known.eq_ignore_ascii_case(&schema))
            {
                schemas.push(schema);
            }
        }
    }
    if schemas.is_empty() {
        schemas.push(crate::catalog::DEFAULT_SCHEMA.to_string());
    }

    functions_for_scope(functions, database, &schemas, true)
}
