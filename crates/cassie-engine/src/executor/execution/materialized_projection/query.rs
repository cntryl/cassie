use super::{
    catalog, virtual_views, Cassie, FunctionMeta, HashMap, ProjectionBuildPlan, QueryError,
    QueryStatement,
};
use crate::app::CassieSession;
use cassie_core::catalog::projection::ProjectionSourceGeneration;
use cassie_maintenance::projections::references::{
    functions_in_select, source_collections as collect_source_collections,
};
use std::collections::BTreeMap;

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
    _user_functions: &HashMap<String, FunctionMeta>,
    context: &cassie_binder::BindingContext,
) -> Result<ProjectionBuildPlan, QueryError> {
    let parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::sql::definition_guard::statement(&parsed).map_err(QueryError::Cassie)?;
    if crate::sql::parameter_count(&parsed) != 0 {
        return Err(QueryError::General(
            "materialized projection definitions cannot contain bind parameters".into(),
        ));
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
    for field in &mut schema.fields {
        let typmod = field.data_type.atttypmod();
        field.data_type = crate::sql::binder::stored_type(field.data_type.clone(), typmod);
    }
    let source_collections = collect_source_collections(&select.source);
    let mut logical = crate::planner::logical::plan(&bound)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut logical, &cassie.catalog);
    Ok(ProjectionBuildPlan {
        logical,
        select: select.as_ref().clone(),
        schema,
        source_collections,
    })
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
