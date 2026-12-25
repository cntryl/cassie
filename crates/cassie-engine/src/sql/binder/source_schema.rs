//! Output schema of derived, CTE and selected generated `FROM` sources.
//!
//! A derived table or CTE is not a catalog object, so its column names and
//! types come from its body: `(SELECT txt AS uid FROM t) d` exposes a TEXT
//! column `uid`, whatever type a same-named column of `t` (or a table named
//! `d`) has.

use super::inference::{infer_cte_schema, infer_source_schema_with_parameters};
use super::{Catalog, CommonTableExpression, DataType, HashMap, QuerySource, Schema};
use crate::catalog::FunctionMeta;
use std::borrow::Cow;

/// `user_functions`, or, for a caller that has no session to resolve names by,
/// the functions of the instance, by which a derived column that holds a
/// function result is typed. A name that two declarations give different return
/// types, or that a built-in function also has, settles no type and is left out.
pub(super) fn visible_or_declared_functions<'a>(
    user_functions: &'a HashMap<String, FunctionMeta>,
    catalog: &Catalog,
) -> Cow<'a, HashMap<String, FunctionMeta>> {
    if !user_functions.is_empty() {
        return Cow::Borrowed(user_functions);
    }
    let declared = catalog.list_functions();
    if declared.is_empty() {
        return Cow::Borrowed(user_functions);
    }
    let unqualified =
        |function: &FunctionMeta| crate::catalog::local_name(&function.name).to_ascii_lowercase();
    let mut returns: HashMap<String, Option<DataType>> = HashMap::new();
    for function in &declared {
        returns
            .entry(unqualified(function))
            .and_modify(|known| {
                if known.as_ref() != Some(&function.return_type) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(function.return_type.clone()));
    }
    let settled = declared
        .into_iter()
        .filter(|function| {
            let name = unqualified(function);
            returns.get(&name).is_some_and(Option::is_some)
                && crate::sql::functions::function(&name).is_none()
        })
        .collect::<Vec<_>>();
    Cow::Owned(crate::catalog::function_resolution::functions_for_scope(
        &settled,
        "postgres",
        &[crate::catalog::DEFAULT_SCHEMA.to_string()],
        false,
    ))
}

/// Returns the output schema of a derived table, CTE declared in `ctes`, or
/// selected generated source. Returns `None` for other sources or when the
/// output schema cannot be inferred.
#[must_use]
pub(crate) fn derived_source_schema(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Option<cassie_catalog::CollectionSchema> {
    derived_source_schema_with_parameters(source, ctes, catalog, user_functions, &[], None)
}

/// Table functions whose output columns can be typed in result metadata.
fn described_source(name: &str) -> bool {
    crate::sql::functions::function(name).is_some()
        || crate::sql::table_sources::is_generated(name)
        || crate::sql::functions::graph_types::is_table_function(name)
        || crate::sql::functions::graph_weighted::is_weighted_paths(name)
}

/// [`derived_source_schema`] with the declared types of parameters. A `LATERAL`
/// query can also read the columns `outer` of the relations around it.
pub(crate) fn derived_source_schema_with_parameters(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer: Option<&Schema>,
) -> Option<cassie_catalog::CollectionSchema> {
    let functions = visible_or_declared_functions(user_functions, catalog);
    let user_functions = &*functions;
    let (name, schema) = match source {
        QuerySource::Values { rows } => {
            let schema = super::values::schema(rows, user_functions, parameter_types).ok()?;
            return Some(cassie_catalog::CollectionSchema::from_type_schema(
                "values", &schema,
            ));
        }
        QuerySource::Aliased {
            alias,
            source: inner,
            ..
        } if matches!(
            inner.as_ref(),
            QuerySource::Values { .. } | QuerySource::Subquery { .. }
        ) || matches!(
            inner.as_ref(),
            QuerySource::TableFunction { function, .. }
                if described_source(&function.name)
        ) =>
        {
            let schema = infer_source_schema_with_parameters(
                source,
                catalog,
                &cte_schemas_with_parameters(ctes, catalog, user_functions, parameter_types),
                user_functions,
                true,
                parameter_types,
            )
            .ok()?;
            (alias, schema)
        }
        QuerySource::TableFunction { name, function, .. } if described_source(&function.name) => {
            let schema = infer_source_schema_with_parameters(
                source,
                catalog,
                &cte_schemas_with_parameters(ctes, catalog, user_functions, parameter_types),
                user_functions,
                true,
                parameter_types,
            )
            .ok()?;
            (name, schema)
        }
        QuerySource::Cte(name) => {
            let schemas =
                cte_schemas_with_parameters(ctes, catalog, user_functions, parameter_types);
            (name, schemas.get(name)?.clone())
        }
        QuerySource::Subquery {
            alias,
            select,
            lateral,
        } => {
            let schemas =
                cte_schemas_with_parameters(ctes, catalog, user_functions, parameter_types);
            let schema = super::inference::infer_select_schema_with_outer(
                select,
                catalog,
                &schemas,
                user_functions,
                parameter_types,
                outer.filter(|_| *lateral),
            )
            .ok()?;
            (alias, schema)
        }
        _ => return None,
    };
    Some(cassie_catalog::CollectionSchema {
        collection: name.clone(),
        fields: schema
            .fields
            .into_iter()
            .map(|field| cassie_catalog::FieldMeta {
                name: field.name,
                data_type: field.data_type,
                domain: None,
                is_indexed: false,
                boost: None,
            })
            .collect(),
    })
}

/// Resolves the existing join source's fields for ordinary result metadata.
/// This schema is not a physical row identity or result-filtering decision.
#[must_use]
pub(crate) fn joined_source_schema(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Option<cassie_catalog::CollectionSchema> {
    if !matches!(source, QuerySource::Join { .. }) {
        return None;
    }
    let schemas = cte_schemas(ctes, catalog, user_functions);
    let schema =
        infer_source_schema_with_parameters(source, catalog, &schemas, user_functions, true, &[])
            .ok()?;
    Some(cassie_catalog::CollectionSchema {
        // This is the existing logical::source_name label, not a catalog object.
        collection: "join".to_string(),
        fields: schema
            .fields
            .into_iter()
            .map(|field| cassie_catalog::FieldMeta {
                name: field.name,
                data_type: field.data_type,
                domain: None,
                is_indexed: false,
                boost: None,
            })
            .collect(),
    })
}

fn cte_schemas(
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> HashMap<String, Schema> {
    let mut schemas = HashMap::new();
    for cte in ctes {
        let Ok(schema) = infer_cte_schema(cte, catalog, &schemas, user_functions) else {
            break;
        };
        schemas.insert(cte.name.clone(), schema);
    }
    schemas
}

fn cte_schemas_with_parameters(
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    functions: &HashMap<String, crate::catalog::FunctionMeta>,
    params: &[i32],
) -> HashMap<String, Schema> {
    let mut schemas = HashMap::new();
    for cte in ctes {
        let Ok(schema) = super::inference::infer_cte_schema_with_parameters(
            cte, catalog, &schemas, functions, params,
        ) else {
            break;
        };
        schemas.insert(cte.name.clone(), schema);
    }
    schemas
}
