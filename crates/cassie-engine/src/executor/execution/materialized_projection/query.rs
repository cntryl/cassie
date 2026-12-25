use super::{
    catalog, virtual_views, BatchRow, Cassie, FunctionMeta, HashMap, ProjectionBuildPlan,
    QueryError, QueryStatement, Schema,
};
use crate::app::CassieSession;
use crate::types::{char_text::canonical_char_text, Value};
use cassie_core::catalog::projection::ProjectionSourceGeneration;
use cassie_maintenance::projections::output_names;
use cassie_maintenance::projections::references::{
    functions_in_select, source_collections as collect_source_collections,
};
use std::collections::BTreeMap;

/// The names of all columns of a view with the column list `listed`. A shorter
/// list names the first columns that PostgreSQL shows; the others, and a hidden
/// row identity, keep theirs.
pub(super) fn leading_column_names(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    query: &str,
    listed: &[String],
    schema: &Schema,
) -> Result<Vec<String>, QueryError> {
    if listed.is_empty() {
        return Ok(Vec::new());
    }
    let parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let hidden = crate::sql::binder::hidden_output_positions(
        &parsed,
        &cassie.catalog,
        context,
        schema.fields.len(),
    )
    .map_err(QueryError::Cassie)?;
    if listed.len() + hidden.len() > schema.fields.len() {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("42601", "too many column names were specified")
                .into(),
        ));
    }
    let mut listed = listed.iter();
    Ok(schema
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            (!hidden.contains(&index))
                .then(|| listed.next().cloned())
                .flatten()
                .unwrap_or_else(|| field.name.clone())
        })
        .collect())
}

pub(super) fn rename_output_schema(
    schema: &mut Schema,
    column_names: &[String],
) -> Result<(), QueryError> {
    output_names::apply_column_names(schema, column_names).map_err(QueryError::General)
}

pub(super) fn rename_rebuilt_output(
    schema: &mut Schema,
    stored: &Schema,
) -> Result<(), QueryError> {
    let output_columns = stored
        .fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    rename_output_schema(schema, &output_columns)
}

pub(super) fn capture_source_generations(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    sources: &[String],
) -> Option<BTreeMap<String, ProjectionSourceGeneration>> {
    if sources.is_empty() {
        return None;
    }
    sources
        .iter()
        .map(|source| {
            if session.is_some_and(|session| session.has_collection_changes(source)) {
                return None;
            }
            cassie
                .midge
                .statement_projection_source_generation(source)
                .ok()
                .flatten()
                .map(|generation| (source.clone(), generation))
        })
        .collect()
}

pub(super) fn plan_projection_query(
    cassie: &Cassie,
    query: &str,
    stored: Option<&crate::types::Schema>,
    context: &cassie_binder::BindingContext,
) -> Result<ProjectionBuildPlan, QueryError> {
    let mut parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::sql::definition_guard::statement(&parsed).map_err(QueryError::Cassie)?;
    if crate::sql::parameter_count(&parsed) != 0 {
        return Err(QueryError::General(
            "materialized projection definitions cannot contain bind parameters".into(),
        ));
    }
    if let (Some(stored), QueryStatement::Select(select)) = (stored, &mut parsed.statement) {
        if crate::sql::binder::historical_star(select, stored, &cassie.catalog, context) {
            select.projection.insert(
                0,
                crate::sql::ast::SelectItem::Column {
                    name: "_id".to_owned(),
                    alias: Some("id".to_owned()),
                },
            );
        }
    }
    let bound = crate::sql::binder::bind_with_context(parsed, &cassie.catalog, context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let QueryStatement::Select(select) = &bound.statement.statement else {
        return Err(QueryError::General(
            "materialized projection definition must be a SELECT".into(),
        ));
    };
    let mut schema = crate::sql::binder::relation_schema(select, &cassie.catalog, context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let mut retyped = Vec::new();
    for (output, field) in schema.fields.iter_mut().enumerate() {
        let typmod = field.data_type.atttypmod();
        let stored = crate::sql::binder::stored_type(field.data_type.clone(), typmod);
        if stored != field.data_type {
            retyped.push(output);
            field.data_type = stored;
        }
    }
    let source_collections = collect_source_collections(&select.source);
    let mut logical = crate::planner::logical::plan(&bound)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut logical, &cassie.catalog);
    Ok(ProjectionBuildPlan {
        logical,
        select: select.as_ref().clone(),
        schema,
        retyped,
        source_collections,
    })
}

/// `rows` without the trailing blanks of the `char` values in the columns
/// `outputs`, which are stored as `text`.
pub(super) fn without_char_blanks(mut rows: Vec<BatchRow>, outputs: &[usize]) -> Vec<BatchRow> {
    for row in &mut rows {
        for output in outputs {
            match row.entries_mut().get_mut(*output) {
                Some((_, Value::Array(array))) => {
                    array.elements_mut().iter_mut().for_each(drop_blanks);
                }
                Some((_, value)) => drop_blanks(value),
                None => {}
            }
        }
    }
    rows
}

fn drop_blanks(value: &mut Value) {
    if let Value::String(text) = value {
        text.truncate(canonical_char_text(text).len());
    }
}

pub(super) fn projection_binding_context(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    projection_name: Option<&str>,
) -> cassie_binder::BindingContext {
    let default_database = cassie.default_database.clone();
    let default_path = vec![crate::catalog::DEFAULT_SCHEMA.to_string()];
    if let Some(session) = session {
        let database = session
            .current_database()
            .unwrap_or(default_database.as_str());
        return if cassie.database_catalog_enforced() {
            cassie_binder::BindingContext::scoped(
                database.to_string(),
                cassie.binding_search_path(session),
            )
        } else {
            cassie_binder::BindingContext::unscoped(
                database.to_string(),
                cassie.binding_search_path(session),
            )
        };
    }

    if let Some(relation) = projection_name.and_then(crate::catalog::RelationId::parse_canonical) {
        let mut path = vec![relation.schema.clone()];
        if !relation
            .schema
            .eq_ignore_ascii_case(crate::catalog::DEFAULT_SCHEMA)
        {
            path.push(crate::catalog::DEFAULT_SCHEMA.to_string());
        }
        return if cassie.database_catalog_enforced() {
            cassie_binder::BindingContext::scoped(relation.database, path)
        } else {
            cassie_binder::BindingContext::unscoped(relation.database, path)
        };
    }

    if cassie.database_catalog_enforced() {
        cassie_binder::BindingContext::scoped(default_database, default_path)
    } else {
        cassie_binder::BindingContext::unscoped(default_database, default_path)
    }
}

pub(super) fn reject_unsupported_sources(
    cassie: &Cassie,
    sources: &[String],
    require_source_collection: bool,
) -> Result<(), QueryError> {
    if require_source_collection && sources.is_empty() {
        return Err(QueryError::General(
            "materialized projection requires at least one source collection".into(),
        ));
    }
    for source in sources {
        if cassie.catalog.is_materialized_projection(source) {
            return Err(QueryError::General(
                "recursive materialized projections are not supported".into(),
            ));
        }
        if virtual_views::schema(source).is_some() {
            return Err(QueryError::General(
                "materialized projections over virtual catalog views are not supported".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn reject_nondeterministic_select(
    select: &crate::sql::ast::SelectStatement,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Result<(), QueryError> {
    for function in functions_in_select(select) {
        let name = function.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "version"
                | "nextval"
                | "currval"
                | "setval"
                | "lastval"
                | "current_schema"
                | "current_database"
                | "current_user"
                | "session_user"
                | "current_role"
                | "search"
                | "search_score"
                | "hybrid_score"
                | "snippet"
        ) {
            return Err(QueryError::General(format!(
                "non-deterministic function '{function}' is not supported in materialized projections"
            )));
        }
        if user_functions
            .get(&name)
            .is_some_and(|function| function.volatility == catalog::Volatility::Volatile)
        {
            return Err(QueryError::General(format!(
                "volatile function '{function}' is not supported in materialized projections"
            )));
        }
    }
    Ok(())
}
