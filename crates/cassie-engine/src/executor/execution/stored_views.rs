//! Creation, replacement and removal of stored views.

use super::command_output::empty as empty_command;
use super::{virtual_views, Cassie, QueryError, QueryStatement};
use crate::sql::ast::CreateViewStatement;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, CatalogObjectKind, QueryResult};

/// Removes the view `name`, a stored name, with the grants on it.
pub(super) fn forget(cassie: &Cassie, name: &str) -> Result<(), QueryError> {
    forget_grants(cassie, name)?;
    cassie
        .midge
        .defer_drop_view(name, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.unregister_view(name);
    Ok(())
}

/// Takes the grants on a view or materialized view away. In a transaction the
/// stored ones go once it commits.
pub(super) fn forget_grants(cassie: &Cassie, name: &str) -> Result<(), QueryError> {
    let Some(target) = cassie.catalog.relation_grant_target(name) else {
        return Ok(());
    };
    if cassie.midge.has_active_transactional_ddl_scope() {
        cassie
            .catalog
            .unregister_role_object_grants_for_target(&target);
        return Ok(());
    }
    let database = crate::catalog::relation_database_name(name)
        .unwrap_or_else(|| cassie.default_database.clone());
    let Some(database) = cassie.catalog.get_database(&database) else {
        return Ok(());
    };
    cassie
        .cleanup_role_object_grants_for_target(&database.physical_family, &target)
        .map_err(QueryError::from)
}

pub(super) fn create_view(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &CreateViewStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    cassie
        .midge
        .with_collection_gates(std::slice::from_ref(&statement.name), || {
            create_view_gated(cassie, session, statement, controls)
        })
}

fn create_view_gated(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &CreateViewStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let existing = cassie.catalog.get_view(&statement.name);
    let taken = cassie.catalog.relation_exists(&statement.name)
        || virtual_views::schema(&statement.name).is_some();
    if taken && statement.if_not_exists {
        return empty_command("CREATE VIEW", controls);
    }
    let replaced = existing.filter(|_| statement.or_replace);
    if taken && replaced.is_none() {
        return Err(CassieError::CatalogObjectAlreadyExists {
            kind: CatalogObjectKind::Relation,
            name: statement.name.clone(),
        }
        .into());
    }

    let parsed = cassie
        .parse_statement_for_session(session, &statement.query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let context = cassie.binding_context_for_session(session);
    let relations = read_relations(cassie, &parsed, &context);
    let bound = crate::sql::binder::bind_with_context(parsed, &cassie.catalog, &context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let QueryStatement::Select(select) = &bound.statement.statement else {
        return Err(QueryError::General(
            "CREATE VIEW requires a SELECT query body".to_string(),
        ));
    };

    let mut schema = crate::sql::binder::relation_schema(select, &cassie.catalog, &context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::sql::binder::validate_and_rename_view_schema(&mut schema, &statement.column_names)
        .map_err(QueryError::from)?;
    let mut metadata =
        crate::catalog::ViewMeta::new(statement.name.clone(), statement.query.clone(), schema);
    metadata.extension_dependency_ids = selected_extension_dependency_ids(cassie, select, &context);
    metadata.function_dependency_ids = selected_function_dependency_ids(cassie, select, &context);
    metadata
        .function_dependency_database
        .clone_from(&context.database);
    metadata
        .function_dependency_search_path
        .clone_from(&context.search_path);
    metadata.definition_relations = relations;

    metadata.definition_semantics_version =
        cassie_sql::definition_guard::DECLARED_COLUMN_LISTS_VERSION;
    cassie
        .midge
        .require_definition_version(metadata.definition_semantics_version)
        .map_err(QueryError::from)?;
    let output = empty_command("CREATE VIEW", controls)?;
    // A replaced view keeps its identity, and with it its grants and comments.
    metadata.object_id = match &replaced {
        Some(view) => view.object_id,
        None => cassie
            .midge
            .allocate_object_id()
            .map_err(|error| QueryError::General(error.to_string()))?,
    };
    cassie
        .midge
        .put_view(&metadata)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_view(metadata);

    Ok(output)
}

/// The stored names of the relations that the written query reads.
fn read_relations(
    cassie: &Cassie,
    parsed: &crate::sql::ast::ParsedStatement,
    context: &cassie_binder::BindingContext,
) -> Vec<String> {
    let QueryStatement::Select(select) = &parsed.statement else {
        return Vec::new();
    };
    crate::sql::binder::select_referenced_relations(select)
        .iter()
        .filter_map(|written| {
            crate::sql::binder::resolve_relation_name(written, &cassie.catalog, context).ok()
        })
        .filter_map(|resolved| {
            super::view_dependents::canonical_relation(cassie, &resolved).or_else(|| {
                crate::catalog::virtual_views::schema_exists(&resolved).then_some(resolved)
            })
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn selected_function_dependency_ids(
    cassie: &Cassie,
    select: &crate::sql::ast::SelectStatement,
    context: &cassie_binder::BindingContext,
) -> Vec<u64> {
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &cassie.catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let mut calls = Vec::new();
    crate::sql::binder::collect_functions(select, &mut calls);
    calls
        .into_iter()
        .filter_map(|call| user_functions.get(&call.name.to_ascii_lowercase()))
        .filter(|function| function.object_id != 0)
        .map(|function| function.object_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn selected_extension_dependency_ids(
    cassie: &Cassie,
    select: &crate::sql::ast::SelectStatement,
    context: &cassie_binder::BindingContext,
) -> Vec<u64> {
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &cassie.catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let mut functions = Vec::new();
    crate::sql::binder::collect_functions(select, &mut functions);
    let mut extension_ids = std::collections::BTreeSet::new();
    for function in functions {
        let lookup = function.name.to_ascii_lowercase();
        if user_functions.get(&lookup).is_some_and(|metadata| {
            function.args.len() == metadata.args.len()
                && !crate::sql::functions::has_distinct_builtin_arity(
                    &function.name,
                    function.args.len(),
                    metadata.args.len(),
                )
        }) {
            continue;
        }
        if let Some(extension) = cassie.catalog.resolve_pgcrypto_digest(
            &context.database,
            &function.name,
            &context.search_path,
        ) {
            extension_ids.insert(extension.object_id);
        }
    }
    if crate::sql::binder::select_uses_vector_extension(select) {
        if let Some(extension) = cassie.catalog.get_extension(&context.database, "vector") {
            extension_ids.insert(extension.object_id);
        }
    }
    for relation in crate::sql::binder::select_referenced_relations(select) {
        if let Some(view) = cassie.catalog.get_view(&relation) {
            extension_ids.extend(view.extension_dependency_ids);
        }
    }
    extension_ids.into_iter().collect()
}
