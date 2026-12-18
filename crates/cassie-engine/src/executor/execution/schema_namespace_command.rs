use super::super::command_output::empty as empty_command;
use super::super::schema_creation::CreationOutcome;
use super::super::schema_sql_rewrite::rewrite_schema_qualified_sql;
use super::super::{catalog, Cassie, QueryError, QueryResult};
use super::{schema_foreign_keys, schema_sequence_rename};
use crate::app::CassieSession;
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::{
    AlterSchemaOperation, AlterSchemaStatement, CreateDatabaseStatement, CreateSchemaStatement,
    DropDatabaseStatement, DropSchemaStatement,
};

#[cfg(test)]
#[path = "schema_namespace_command/database_retirement_tests.rs"]
mod database_retirement_tests;

/// Whether `schema` names the system-owned reserved schema.
fn reserved(cassie: &Cassie, schema: &str) -> bool {
    cassie
        .catalog
        .is_reserved_graph_schema(&cassie.default_database, schema)
}

pub(in crate::executor::execution) fn create_schema(
    cassie: &Cassie,
    statement: &CreateSchemaStatement,
    controls: &QueryExecutionControls,
) -> Result<CreationOutcome, QueryError> {
    if reserved(cassie, &statement.schema) {
        if statement.if_not_exists {
            return CreationOutcome::unchanged("CREATE SCHEMA", controls);
        }
        return Err(crate::catalog::graph_schema::reserved_schema_error("create a schema").into());
    }
    if statement.if_not_exists && cassie.catalog.namespace_exists(&statement.schema) {
        return CreationOutcome::unchanged("CREATE SCHEMA", controls);
    }

    let output = empty_command("CREATE SCHEMA", controls)?;
    let namespace = cassie
        .midge
        .create_namespace(&statement.schema)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_namespace_meta(namespace);

    Ok(CreationOutcome::created(output))
}

pub(crate) fn create_database(
    cassie: &Cassie,
    statement: &CreateDatabaseStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("CREATE DATABASE", controls)?;
    let _database = cassie.create_logical_database(&statement.name, statement.if_not_exists)?;

    Ok(output)
}

fn drop_schema_composite_types(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    for composite in cassie
        .catalog
        .list_composite_types()
        .into_iter()
        .filter(|composite| object_in_schema(&composite.name, schema))
    {
        cassie
            .midge
            .delete_composite_type(&composite.database, &composite.name)
            .map_err(QueryError::from)?;
        cassie.catalog.unregister_composite_type(&composite.name);
    }
    Ok(())
}

/// Refuses `DROP SCHEMA ... CASCADE` while an object outside the schema uses one of its types.
fn reject_outside_dependents(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    reject_outside_type_dependents(cassie, schema)?;
    crate::executor::execution::enum_schema_scope::reject_outside_dependents(cassie, schema)?;
    crate::executor::execution::domain_schema_scope::reject_outside_dependents(cassie, schema)
}

/// Whether `schema` holds a function or procedure. A routine is a schema
/// object like any other: it blocks a plain `DROP SCHEMA` and a cascade drops it.
fn schema_has_routines(cassie: &Cassie, schema: &str) -> bool {
    cassie
        .catalog
        .list_functions()
        .into_iter()
        .any(|function| object_in_schema(&function.name, schema))
        || cassie
            .catalog
            .list_procedures()
            .into_iter()
            .any(|procedure| object_in_schema(&procedure.name, schema))
}

/// Drops the functions and procedures of `schema`, so none outlives it and
/// keeps resolving through `regprocedure` or a qualified call.
fn drop_schema_routines(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    for function in cassie
        .catalog
        .list_functions()
        .into_iter()
        .filter(|function| object_in_schema(&function.name, schema))
    {
        cassie
            .midge
            .delete_function(&function.name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_function(&function.name);
    }
    for procedure in cassie
        .catalog
        .list_procedures()
        .into_iter()
        .filter(|procedure| object_in_schema(&procedure.name, schema))
    {
        cassie
            .midge
            .delete_procedure(&procedure.name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_procedure(&procedure.name);
    }
    Ok(())
}

/// Drops the property graphs and routines of `schema`, then its composite, enum
/// and domain types. Routines go first: their arguments may use the schema's types.
fn drop_schema_types(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    crate::executor::execution::property_graph_dependents::drop_schema_graphs(cassie, schema)?;
    drop_schema_routines(cassie, schema)?;
    drop_schema_composite_types(cassie, schema)?;
    crate::executor::execution::enum_schema_scope::drop_schema_enums(cassie, schema)?;
    crate::executor::execution::domain_schema_scope::drop_schema_domains(cassie, schema)
}

/// Drops every type, view, table and sequence a `CASCADE` schema drop owns.
fn drop_cascaded_objects(
    cassie: &Cassie,
    schema: &str,
    transactional: bool,
) -> Result<(), QueryError> {
    drop_schema_types(cassie, schema)?;
    let schema_views = cassie
        .catalog
        .list_views()
        .into_iter()
        .filter(|view| object_in_schema(&view.name, schema))
        .collect::<Vec<_>>();
    for view in schema_views {
        cassie
            .midge
            .defer_drop_view(&view.name, cassie.runtime.schema_epoch())
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_view(&view.name);
    }

    let schema_collections = cassie
        .catalog
        .list_collections_canonical()
        .into_iter()
        .filter(|collection| object_in_schema(&collection.name, schema))
        .collect::<Vec<_>>();
    for collection in schema_collections {
        schema_foreign_keys::drop_referencing_foreign_keys_on_table(cassie, &collection.name)?;
        cassie
            .midge
            .defer_drop_collection(&collection.name, cassie.runtime.schema_epoch())
            .map_err(|error| QueryError::General(error.to_string()))?;
        super::cleanup_relation_comments(cassie, &collection.name, collection.storage_id)?;
        cleanup_table_role_grants_after_drop(
            cassie,
            transactional,
            &collection.name,
            collection.storage_id,
        )?;
        schema_sequence_rename::drop_owned_table_sequences(cassie, &collection.name)?;
        cassie
            .catalog
            .unregister_collection(&collection.name)
            .map_err(|error| QueryError::General(error.to_string()))?;
    }

    let schema_sequences = cassie
        .catalog
        .list_sequences()
        .into_iter()
        .filter(|sequence| object_in_schema(&sequence.name, schema))
        .collect::<Vec<_>>();
    for sequence in schema_sequences {
        cassie
            .midge
            .delete_sequence(&sequence.name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_sequence(&sequence.name);
    }
    Ok(())
}

pub(crate) fn drop_schema(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DropSchemaStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if reserved(cassie, &statement.schema) {
        return Err(crate::catalog::graph_schema::reserved_schema_error("drop a schema").into());
    }
    if statement.if_exists && !cassie.catalog.namespace_exists(&statement.schema) {
        return empty_command("DROP SCHEMA", controls);
    }
    if !statement.cascade && !schema_is_empty(cassie, &statement.schema) {
        return Err(QueryError::General(format!(
            "namespace '{}' is not empty",
            statement.schema
        )));
    }

    let namespace = cassie
        .catalog
        .get_namespace(&statement.schema)
        .ok_or_else(|| {
            QueryError::General(format!("namespace '{}' does not exist", statement.schema))
        })?;
    let namespace_database_name = crate::catalog::schema_database_name(&namespace.name)
        .unwrap_or_else(|| cassie.default_database.clone());
    let namespace_database = cassie
        .midge
        .get_database(&namespace_database_name)
        .map_err(QueryError::from)?
        .ok_or_else(|| QueryError::General("namespace database is unavailable".to_owned()))?;
    let namespace_database_family = namespace_database.physical_family;
    let transactional = session.is_some_and(CassieSession::is_transaction_active);
    if statement.cascade {
        reject_outside_dependents(cassie, &statement.schema)?;
    }
    let output = empty_command("DROP SCHEMA", controls)?;
    if statement.cascade {
        drop_cascaded_objects(cassie, &statement.schema, transactional)?;
    }
    cassie
        .midge
        .drop_namespace(&statement.schema)
        .map_err(|error| QueryError::General(error.to_string()))?;
    super::cleanup_schema_comment(cassie, &namespace_database_name, &statement.schema)?;
    let target = crate::catalog::RoleGrantTarget::Schema(namespace.object_id);
    if transactional {
        cassie
            .catalog
            .unregister_role_object_grants_for_target(&target);
    } else {
        cassie
            .cleanup_role_object_grants_for_target(&namespace_database_family, &target)
            .map_err(QueryError::from)?;
    }
    cassie.catalog.unregister_namespace(&statement.schema);

    Ok(output)
}

pub(super) fn cleanup_table_role_grants_after_drop(
    cassie: &Cassie,
    transactional: bool,
    collection_name: &str,
    storage_id: u64,
) -> Result<(), QueryError> {
    let target = crate::catalog::RoleGrantTarget::Table(storage_id);
    if transactional {
        cassie
            .catalog
            .unregister_role_object_grants_for_target(&target);
        return Ok(());
    }
    let database_name = crate::catalog::relation_database_name(collection_name)
        .unwrap_or_else(|| cassie.default_database.clone());
    let database_family = cassie
        .midge
        .get_database(&database_name)
        .map_err(QueryError::from)?
        .map(|database| database.physical_family)
        .ok_or_else(|| QueryError::General("table database is unavailable".to_owned()))?;
    cassie
        .cleanup_role_object_grants_for_target(&database_family, &target)
        .map_err(QueryError::from)
}

/// A cascade may drop a schema's types only when nothing outside the schema
/// still uses them; PostgreSQL reports such a dependent with `2BP01`.
fn reject_outside_type_dependents(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    for composite in cassie
        .catalog
        .list_composite_types()
        .into_iter()
        .filter(|composite| object_in_schema(&composite.name, schema))
    {
        let outside = cassie
            .catalog
            .composite_type_dependents_with_owner(composite.type_oid())
            .into_iter()
            .filter(|(owner, _)| !object_in_schema(owner, schema))
            .map(|(_, phrase)| format!("{phrase} depends on type {}", composite.local_name()))
            .collect::<Vec<_>>();
        if !outside.is_empty() {
            return Err(QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "2BP01",
                    format!(
                        "cannot drop type {} because other objects depend on it",
                        composite.local_name()
                    ),
                )
                .with_detail(outside.join("\n"))
                .into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn drop_database(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &DropDatabaseStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let Some(database) = cassie.midge.get_database(&statement.name)? else {
        if statement.if_exists {
            return empty_command("DROP DATABASE", controls);
        }
        return Err(QueryError::General(
            "database metadata is unavailable".to_string(),
        ));
    };
    let Some(session) = session else {
        return Err(QueryError::General(
            "DROP DATABASE requires a session".to_string(),
        ));
    };
    if session
        .current_database()
        .is_some_and(|database| database.eq_ignore_ascii_case(&statement.name))
    {
        return Err(QueryError::General(format!(
            "cannot drop the currently open database '{}'",
            statement.name
        )));
    }
    if cassie.catalog.get_database(&statement.name).as_ref() == Some(&database)
        && !database_is_empty(cassie, &statement.name)
    {
        return Err(QueryError::General(format!(
            "database '{}' is not empty",
            statement.name
        )));
    }

    let output = empty_command("DROP DATABASE", controls)?;
    cassie
        .midge
        .drop_database_owner_with_retirement(&database, |database| {
            unregister_retired_database(cassie, database);
        })?;
    Ok(output)
}

fn unregister_retired_database(cassie: &Cassie, database: &crate::catalog::DatabaseMeta) {
    let name = &database.name;
    let public_schema = crate::catalog::canonical_schema_name(name, crate::catalog::DEFAULT_SCHEMA);
    cassie
        .metadata_write_catalog
        .unregister_object_comments_for_database(name);
    cassie
        .catalog
        .unregister_role_object_grants_for_database(&database.physical_family);
    cassie.catalog.unregister_namespace(&public_schema);
    cassie
        .catalog
        .unregister_namespace(&crate::catalog::graph_schema::graph_schema_namespace(name));
    cassie.catalog.unregister_composite_types_for_database(name);
    cassie.catalog.unregister_domain_types_for_database(name);
    cassie.catalog.unregister_enum_types_for_database(name);
    for extension in cassie.catalog.list_extensions_for_database(name) {
        cassie.catalog.unregister_extension(name, &extension.name);
    }
    cassie.catalog.unregister_database(name);
}

pub(crate) fn alter_schema(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &AlterSchemaStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let next_schema = match &statement.operation {
        AlterSchemaOperation::RenameTo { schema } => schema.clone(),
    };
    let target_schema = statement.schema.clone();
    if reserved(cassie, &target_schema) || reserved(cassie, &next_schema) {
        return Err(crate::catalog::graph_schema::reserved_schema_error("rename a schema").into());
    }

    if cassie.catalog.namespace_exists(&next_schema) {
        return Err(QueryError::General(format!(
            "namespace '{next_schema}' already exists"
        )));
    }

    let view_renames = prepare_schema_view_renames(cassie, &target_schema, &next_schema)?;
    let function_renames = prepare_schema_function_renames(cassie, &target_schema, &next_schema);
    let views_to_validate = view_renames
        .iter()
        .map(|(_, view)| view.clone())
        .collect::<Vec<_>>();
    validate_schema_rewrites(
        cassie,
        &target_schema,
        &next_schema,
        &function_renames,
        &view_renames,
    )?;
    let output = empty_command("ALTER SCHEMA", controls)?;
    cassie
        .midge
        .rename_namespace_metadata(
            &target_schema,
            &next_schema,
            &function_renames,
            &view_renames,
        )
        .map_err(QueryError::from)?;
    rename_schema_descendants(cassie, session, &target_schema, &next_schema)?;
    cassie.hydrate_catalog()?;
    for view in &views_to_validate {
        super::schema_table_rename::validate_rewritten_view(cassie, view, "schema")?;
    }

    Ok(output)
}

fn rename_schema_descendants(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    current_schema: &str,
    next_schema: &str,
) -> Result<(), QueryError> {
    let collection_renames = cassie
        .catalog
        .list_collections_canonical()
        .into_iter()
        .filter(|collection| object_in_schema(&collection.name, current_schema))
        .map(|collection| {
            (
                collection.name.clone(),
                rewrite_relation_name_for_schema(&collection.name, current_schema, next_schema),
            )
        })
        .collect::<Vec<_>>();
    let relation_renames = relation_rename_map(&collection_renames);

    rename_schema_collections(cassie, session, &collection_renames)?;
    schema_sequence_rename::rename_schema_sequences(
        cassie,
        current_schema,
        next_schema,
        &relation_renames,
    )?;
    crate::executor::execution::property_graph_dependents::rename_schema(
        cassie,
        current_schema,
        next_schema,
        &relation_renames,
    )?;
    rename_schema_rollups(cassie, current_schema, next_schema, &relation_renames)?;
    rename_schema_retention_policies(cassie, current_schema, next_schema, &relation_renames)?;
    rename_schema_materialized_projections(cassie, current_schema, next_schema, &relation_renames)?;

    Ok(())
}

fn prepare_schema_function_renames(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
) -> Vec<(String, crate::catalog::FunctionMeta)> {
    let mut rewrites = Vec::new();
    for mut function in cassie.catalog.list_functions() {
        if !object_in_schema(&function.name, current_schema) {
            continue;
        }
        let current_name = function.name.clone();
        function.name =
            rewrite_relation_name_for_schema(&function.name, current_schema, next_schema);
        rewrites.push((current_name, function));
    }
    rewrites
}

pub(crate) type RelationRenames = std::collections::HashMap<String, String>;

fn relation_rename_map(collection_renames: &[(String, String)]) -> RelationRenames {
    collection_renames.iter().cloned().collect()
}

fn rename_schema_collections(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection_renames: &[(String, String)],
) -> Result<(), QueryError> {
    for (current, next) in collection_renames {
        cassie.midge.rename_collection(current, next)?;
    }
    if let Some(session) = session {
        session
            .rename_transaction_collections(collection_renames)
            .map_err(QueryError::from)?;
    }
    Ok(())
}

fn prepare_schema_view_renames(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
) -> Result<Vec<(String, crate::catalog::ViewMeta)>, QueryError> {
    let current_local = crate::catalog::local_name(current_schema);
    let next_local = crate::catalog::local_name(next_schema);
    let mut rewrites = Vec::new();
    for mut view in cassie.catalog.list_views() {
        let current_name = view.name.clone();
        let current_query = view.query.clone();
        let current_function_search_path = view.function_dependency_search_path.clone();
        let parsed = super::super::domain_view_dependents::parse_view(cassie, &view.query, None);
        if parsed.is_none() && has_schema_qualified_name(&view.query, &current_local) {
            return Err(unsafe_view_rename_error(&view.name));
        }
        let rewritten =
            rewrite_schema_qualified_sql(cassie, &view.query, &current_local, &next_local);
        if parsed.is_some() && rewritten != view.query {
            let reparsed =
                super::super::domain_view_dependents::parse_view(cassie, &rewritten, None);
            if reparsed.is_none() {
                return Err(unsafe_view_rename_error(&view.name));
            }
            view.query = rewritten;
        }
        if object_in_schema(&view.name, current_schema) {
            view.name = rewrite_relation_name_for_schema(&view.name, current_schema, next_schema);
        }
        for schema in &mut view.function_dependency_search_path {
            if schema.eq_ignore_ascii_case(&current_local) {
                schema.clone_from(&next_local);
            }
        }
        if view.name != current_name
            || view.query != current_query
            || view.function_dependency_search_path != current_function_search_path
        {
            rewrites.push((current_name, view));
        }
    }
    Ok(rewrites)
}

fn validate_schema_rewrites(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
    function_renames: &[(String, crate::catalog::FunctionMeta)],
    view_renames: &[(String, crate::catalog::ViewMeta)],
) -> Result<(), QueryError> {
    let catalog = cassie.catalog.detached_transaction_snapshot();
    for collection in catalog
        .list_collections_canonical()
        .into_iter()
        .filter(|collection| object_in_schema(&collection.name, current_schema))
    {
        let next = rewrite_relation_name_for_schema(&collection.name, current_schema, next_schema);
        catalog
            .rename_collection(&collection.name, &next)
            .map_err(|error| QueryError::General(error.to_string()))?;
    }
    catalog.rename_namespace(current_schema, next_schema);
    for (current, function) in function_renames {
        catalog.unregister_function(current);
        catalog.register_function(function.clone());
    }
    for (current, view) in view_renames {
        catalog.unregister_view(current);
        catalog.register_view(view.clone());
    }
    for (_, view) in view_renames {
        super::schema_table_rename::validate_rewritten_view_in_catalog(
            cassie, &catalog, view, "schema",
        )?;
    }
    Ok(())
}

fn has_schema_qualified_name(sql: &str, schema: &str) -> bool {
    let tokens = crate::executor::execution::sql_text_tokens::tokenize(sql);
    crate::executor::execution::sql_text_tokens::chains(sql, &tokens)
        .into_iter()
        .any(|chain| {
            (0..chain.parts.len().saturating_sub(1)).any(|part| {
                let token = tokens[chain.parts[part]];
                token.identifier(sql).is_some_and(|identifier| {
                    if token.text(sql).starts_with('"') {
                        identifier == schema
                    } else {
                        identifier.eq_ignore_ascii_case(schema)
                    }
                })
            })
        })
}

fn unsafe_view_rename_error(view: &str) -> QueryError {
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(
            "2BP01",
            "cannot rename schema because a dependent view cannot be safely rewritten",
        )
        .with_detail(format!("dependent object: view {view}"))
        .into(),
    )
}

fn rename_schema_rollups(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
    relation_renames: &RelationRenames,
) -> Result<(), QueryError> {
    for mut rollup in cassie.catalog.list_rollups() {
        let current_name = rollup.name.clone();
        let next_name = rewrite_relation_name_from_map(
            &rollup.name,
            relation_renames,
            current_schema,
            next_schema,
        );
        let next_source = rewrite_relation_name_from_map(
            &rollup.source_collection,
            relation_renames,
            current_schema,
            next_schema,
        );
        let next_output = rewrite_relation_name_from_map(
            &rollup.output_collection,
            relation_renames,
            current_schema,
            next_schema,
        );
        if current_name == next_name
            && rollup.source_collection == next_source
            && rollup.output_collection == next_output
        {
            continue;
        }
        rollup.name = next_name;
        rollup.source_collection = next_source;
        rollup.output_collection = next_output;
        cassie.midge.delete_rollup(&current_name)?;
        cassie.midge.put_rollup(&rollup)?;
    }
    Ok(())
}

fn rename_schema_retention_policies(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
    relation_renames: &RelationRenames,
) -> Result<(), QueryError> {
    for mut policy in cassie.catalog.list_retention_policies() {
        let current_name = policy.name.clone();
        let next_name = rewrite_relation_name_from_map(
            &policy.name,
            relation_renames,
            current_schema,
            next_schema,
        );
        let next_collection = rewrite_relation_name_from_map(
            &policy.collection,
            relation_renames,
            current_schema,
            next_schema,
        );
        if current_name == next_name && policy.collection == next_collection {
            continue;
        }
        policy.name = next_name;
        policy.collection = next_collection;
        cassie.midge.delete_retention_policy(&current_name)?;
        cassie.midge.put_retention_policy(&policy)?;
    }
    Ok(())
}

fn rename_schema_materialized_projections(
    cassie: &Cassie,
    current_schema: &str,
    next_schema: &str,
    relation_renames: &RelationRenames,
) -> Result<(), QueryError> {
    for mut projection in cassie
        .catalog
        .list_projection_metadata()
        .into_iter()
        .filter(|projection| projection.kind == catalog::ProjectionKind::Materialized)
    {
        let current_name = projection.collection.clone();
        let next_name = rewrite_relation_name_from_map(
            &projection.collection,
            relation_renames,
            current_schema,
            next_schema,
        );
        let mut changed = current_name != next_name;
        projection.collection.clone_from(&next_name);
        if projection.projection_id == current_name {
            projection.projection_id.clone_from(&next_name);
        }
        if let Some(materialized) = projection.materialized.as_mut() {
            materialized.name.clone_from(&next_name);
            materialized.query = rewrite_schema_qualified_sql(
                cassie,
                &materialized.query,
                &crate::catalog::local_name(current_schema),
                &crate::catalog::local_name(next_schema),
            );
            let next_output = rewrite_relation_name_from_map(
                &materialized.output_collection,
                relation_renames,
                current_schema,
                next_schema,
            );
            changed |= materialized.output_collection != next_output;
            materialized.output_collection = next_output;
            for source_collection in &mut materialized.source_collections {
                let next_source = rewrite_relation_name_from_map(
                    source_collection,
                    relation_renames,
                    current_schema,
                    next_schema,
                );
                changed |= *source_collection != next_source;
                *source_collection = next_source;
            }
        }
        for version in &mut projection.versions {
            let next_output = rewrite_relation_name_from_map(
                &version.output_collection,
                relation_renames,
                current_schema,
                next_schema,
            );
            changed |= version.output_collection != next_output;
            version.output_collection = next_output;
        }
        if let Some(target) = projection.integrity.target.as_mut() {
            let next_target = rewrite_relation_name_from_map(
                target,
                relation_renames,
                current_schema,
                next_schema,
            );
            changed |= *target != next_target;
            *target = next_target;
        }
        if !changed {
            continue;
        }
        cassie.midge.delete_projection_metadata(&current_name)?;
        cassie.midge.put_projection_metadata(&projection)?;
    }
    Ok(())
}

fn schema_is_empty(cassie: &Cassie, schema: &str) -> bool {
    !cassie
        .catalog
        .list_collections_canonical()
        .into_iter()
        .any(|collection| object_in_schema(&collection.name, schema))
        && !cassie
            .catalog
            .list_views()
            .into_iter()
            .any(|view| object_in_schema(&view.name, schema))
        && !cassie
            .catalog
            .list_sequences()
            .into_iter()
            .any(|sequence| object_in_schema(&sequence.name, schema))
        && !cassie
            .catalog
            .list_composite_types()
            .into_iter()
            .any(|composite| object_in_schema(&composite.name, schema))
        && !schema_has_routines(cassie, schema)
        && !crate::executor::execution::domain_schema_scope::schema_has_domains(cassie, schema)
        && !crate::executor::execution::enum_schema_scope::schema_has_enums(cassie, schema)
        && !crate::executor::execution::property_graph_dependents::schema_has_graphs(cassie, schema)
        && !cassie
            .catalog
            .list_projection_metadata()
            .into_iter()
            .filter(|projection| projection.kind == catalog::ProjectionKind::Materialized)
            .any(|projection| object_in_schema(&projection.collection, schema))
        && !cassie
            .catalog
            .list_rollups()
            .into_iter()
            .any(|rollup| object_in_schema(&rollup.name, schema))
        && !cassie
            .catalog
            .list_retention_policies()
            .into_iter()
            .any(|policy| object_in_schema(&policy.name, schema))
}

fn database_is_empty(cassie: &Cassie, database: &str) -> bool {
    !cassie
        .catalog
        .list_namespaces()
        .into_iter()
        .any(|namespace| {
            crate::catalog::schema_belongs_to_database(&namespace.name, database)
                && !crate::catalog::local_name(&namespace.name)
                    .eq_ignore_ascii_case(crate::catalog::DEFAULT_SCHEMA)
                && namespace.system_owner.is_none()
        })
        && !cassie
            .catalog
            .list_collections_canonical()
            .into_iter()
            .any(|collection| {
                crate::catalog::relation_belongs_to_database(&collection.name, database)
            })
        && !cassie
            .catalog
            .list_views()
            .into_iter()
            .any(|view| crate::catalog::relation_belongs_to_database(&view.name, database))
        && !cassie
            .catalog
            .list_sequences()
            .into_iter()
            .any(|sequence| crate::catalog::relation_belongs_to_database(&sequence.name, database))
        && !cassie
            .catalog
            .list_functions()
            .into_iter()
            .any(|function| crate::catalog::relation_belongs_to_database(&function.name, database))
        && !cassie
            .catalog
            .list_procedures()
            .into_iter()
            .any(|procedure| {
                crate::catalog::relation_belongs_to_database(&procedure.name, database)
            })
        && !crate::executor::execution::property_graph_dependents::database_has_graphs(
            cassie, database,
        )
        && !cassie
            .catalog
            .list_projection_metadata()
            .into_iter()
            .filter(|projection| projection.kind == catalog::ProjectionKind::Materialized)
            .any(|projection| {
                crate::catalog::relation_belongs_to_database(&projection.collection, database)
            })
        && !cassie
            .catalog
            .list_rollups()
            .into_iter()
            .any(|rollup| crate::catalog::relation_belongs_to_database(&rollup.name, database))
        && !cassie
            .catalog
            .list_retention_policies()
            .into_iter()
            .any(|policy| crate::catalog::relation_belongs_to_database(&policy.name, database))
}

pub(crate) fn object_in_schema(name: &str, schema: &str) -> bool {
    let (object_database, object_schema) = match crate::catalog::parse_name(name) {
        Ok(crate::catalog::ParsedName::DatabaseQualified {
            database, schema, ..
        }) => (Some(database), schema),
        Ok(crate::catalog::ParsedName::SchemaQualified { schema, .. }) => (None, schema),
        Ok(crate::catalog::ParsedName::Unqualified(_)) => {
            (None, crate::catalog::DEFAULT_SCHEMA.to_owned())
        }
        Err(_) => return false,
    };
    if !crate::catalog::name_matches(&crate::catalog::local_name(schema), &object_schema) {
        return false;
    }

    let target_database = crate::catalog::schema_database_name(schema);
    target_database.as_ref().is_none_or(|database| {
        object_database
            .as_ref()
            .is_none_or(|object_database| object_database.eq_ignore_ascii_case(database))
    })
}

pub(crate) fn rewrite_relation_name_for_schema(
    name: &str,
    _current_schema: &str,
    next_schema: &str,
) -> String {
    match crate::catalog::parse_name(name) {
        Ok(crate::catalog::ParsedName::DatabaseQualified { database, .. }) => {
            crate::catalog::canonical_relation_name(
                &database,
                &crate::catalog::local_name(next_schema),
                &crate::catalog::local_name(name),
            )
        }
        Ok(crate::catalog::ParsedName::SchemaQualified { .. }) => format!(
            "{}.{}",
            crate::catalog::local_name(next_schema),
            crate::catalog::local_name(name)
        ),
        _ => name.to_string(),
    }
}

pub(crate) fn rewrite_relation_name_from_map(
    name: &str,
    relation_renames: &std::collections::HashMap<String, String>,
    current_schema: &str,
    next_schema: &str,
) -> String {
    relation_renames.get(name).cloned().unwrap_or_else(|| {
        if object_in_schema(name, current_schema) {
            rewrite_relation_name_for_schema(name, current_schema, next_schema)
        } else {
            name.to_string()
        }
    })
}
