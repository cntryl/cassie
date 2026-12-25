use super::command_output::empty as empty_command;
use super::{catalog, virtual_views, Cassie, QueryError, QueryStatement};
use crate::app::CassieSession;
use crate::sql::ast::{
    AlterTableOperation, AlterTableStatement, CreateViewStatement, DropTableStatement,
    DropViewStatement,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_runtime::QueryResult;

#[cfg(test)]
#[path = "schema_command/drop_column_metadata_tests.rs"]
mod drop_column_metadata_tests;

#[path = "comment_cleanup.rs"]
mod comment_cleanup;
pub(in crate::executor::execution) use comment_cleanup::{
    cleanup_relation_comments, cleanup_schema_comment,
};
#[path = "access_method_conversion.rs"]
mod access_method_conversion;
#[path = "schema_using.rs"]
mod using;

#[path = "schema_command/add_column.rs"]
mod add_column;
#[path = "scalar_index_rename.rs"]
mod scalar_index_rename;
#[path = "schema_constraint_helpers.rs"]
pub(super) mod schema_constraint_helpers;
#[path = "schema_foreign_keys.rs"]
pub(super) mod schema_foreign_keys;
#[path = "schema_index_command.rs"]
mod schema_index_command;
#[path = "schema_namespace_command.rs"]
pub(super) mod schema_namespace_command;
#[path = "schema_sequence_rename.rs"]
pub(super) mod schema_sequence_rename;
#[path = "schema_table_rename.rs"]
mod schema_table_rename;
pub(super) use schema_index_command::{alter_index_storage_parameters, drop_index, reindex};
pub(super) use schema_namespace_command::{
    alter_schema, create_database, create_schema, drop_database, drop_schema,
};
use schema_table_rename::{
    alter_table_rename_column, alter_table_rename_table, alter_table_set_schema,
};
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
    if statement.if_not_exists
        && (cassie.catalog.relation_exists(&statement.name)
            || virtual_views::schema(&statement.name).is_some())
    {
        return empty_command("CREATE VIEW", controls);
    }
    if cassie.catalog.relation_exists(&statement.name)
        || virtual_views::schema(&statement.name).is_some()
    {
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

    metadata.definition_semantics_version =
        cassie_sql::definition_guard::DECLARED_COLUMN_LISTS_VERSION;
    cassie
        .midge
        .require_definition_version(metadata.definition_semantics_version)
        .map_err(QueryError::from)?;
    let output = empty_command("CREATE VIEW", controls)?;
    metadata.object_id = cassie
        .midge
        .allocate_object_id()
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .midge
        .put_view(&metadata)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_view(metadata);

    Ok(output)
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

pub(super) fn drop_view(
    cassie: &Cassie,
    statement: &DropViewStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("DROP VIEW", controls)?;
    let names = std::iter::once(&statement.name)
        .chain(&statement.additional_names)
        .map(String::as_str)
        .collect::<Vec<_>>();
    for name in &names {
        drop_view_target(cassie, name, statement.if_exists, statement.cascade, &names)?;
    }
    Ok(output)
}

fn drop_view_target(
    cassie: &Cassie,
    name: &str,
    if_exists: bool,
    cascade: bool,
    dropped_together: &[&str],
) -> Result<(), QueryError> {
    let Some(view) = cassie.catalog.get_view(name) else {
        if if_exists {
            return Ok(());
        }
        return Err(QueryError::General(format!("view '{name}' does not exist")));
    };
    let dependents = super::view_dependents::with_transitive_dependents(
        cassie,
        super::view_dependents::views_reading(cassie, &view.name),
    );
    let blocking = dependents
        .iter()
        .filter(|dependent| {
            !dropped_together.iter().any(|listed| {
                cassie
                    .catalog
                    .get_view(listed)
                    .is_some_and(|found| found.name == dependent.name)
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if !cascade && !blocking.is_empty() {
        return Err(dependent_object_error("view", name, &blocking));
    }
    for dependent in blocking {
        // A listed view not yet reached is dropped by its own turn.
        if cassie.catalog.get_view(&dependent.name).is_some() {
            drop_stored_view(cassie, &dependent)?;
        }
    }
    // Storage and catalog removal use exact keys, so drop the stored view name
    // rather than the name as it was typed.
    cassie
        .midge
        .defer_drop_view(&view.name, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.unregister_view(&view.name);

    Ok(())
}

pub(super) fn drop_table(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DropTableStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("DROP TABLE", controls)?;
    let targets = std::iter::once(&statement.table)
        .chain(&statement.additional_tables)
        .map(String::as_str)
        .collect::<Vec<_>>();
    for table in &targets {
        drop_table_target(
            cassie,
            session,
            table,
            statement.if_exists,
            statement.cascade,
            &targets,
        )?;
    }
    Ok(output)
}

fn drop_table_target(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    if_exists: bool,
    cascade: bool,
    dropped_together: &[&str],
) -> Result<(), QueryError> {
    if if_exists && !cassie.catalog.exists(table) {
        return Ok(());
    }
    super::property_graph_dependents::reject_table_drop(cassie, table, cascade)?;
    super::type_alter::reject_row_type_dependents(cassie, table, cascade)?;
    super::sequence_default_dependents::resolve_for_table(
        cassie,
        table,
        cascade,
        dropped_together,
    )?;
    let dependent_views = super::view_dependents::with_transitive_dependents(
        cassie,
        super::view_dependents::views_reading(cassie, table),
    );
    if !cascade && !dependent_views.is_empty() {
        return Err(dependent_object_error("table", table, &dependent_views));
    }
    if cascade {
        schema_foreign_keys::drop_referencing_foreign_keys_on_table(cassie, table)?;
    } else {
        schema_foreign_keys::reject_referenced_table_drop(cassie, table)?;
    }

    for view in dependent_views {
        drop_stored_view(cassie, &view)?;
    }
    let collection = cassie.catalog.get_collection(table).ok_or_else(|| {
        QueryError::Cassie(cassie_runtime::CassieError::CatalogObjectNotFound {
            kind: cassie_runtime::CatalogObjectKind::Relation,
            name: table.to_owned(),
        })
    })?;
    cassie
        .midge
        .defer_drop_collection(table, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cleanup_relation_comments(cassie, &collection.name, collection.storage_id)?;
    schema_namespace_command::cleanup_table_role_grants_after_drop(
        cassie,
        session.is_some_and(CassieSession::is_transaction_active),
        &collection.name,
        collection.storage_id,
    )?;
    schema_sequence_rename::drop_owned_table_sequences(cassie, table)?;
    if let Some(session) = session {
        // Rows staged for the dropped relation must not reach a successor
        // relation created under the same name later in this transaction.
        session.discard_staged_writes_for_relation(&collection.name)?;
        if collection.name != table {
            session.discard_staged_writes_for_relation(table)?;
        }
    }
    cassie
        .catalog
        .unregister_collection(table)
        .map_err(|error| QueryError::General(error.to_string()))?;

    Ok(())
}

fn drop_stored_view(cassie: &Cassie, view: &crate::catalog::ViewMeta) -> Result<(), QueryError> {
    cassie
        .midge
        .defer_drop_view(&view.name, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.unregister_view(&view.name);
    Ok(())
}

fn dependent_object_error(
    kind: &str,
    name: &str,
    views: &[crate::catalog::ViewMeta],
) -> QueryError {
    let display_name = name.rsplit('.').next().unwrap_or(name);
    let dependent = views
        .iter()
        .map(|view| format!("view {}", view.name))
        .collect::<Vec<_>>()
        .join(", ");
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(
            "2BP01",
            format!("cannot drop {kind} {display_name} because other objects depend on it"),
        )
        .with_detail(format!("dependent objects: {dependent}"))
        .into(),
    )
}

pub(super) fn alter_table(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &AlterTableStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if statement.if_exists && !cassie.catalog.exists(&statement.table) {
        return empty_command("ALTER TABLE", controls);
    }
    let output = empty_command("ALTER TABLE", controls)?;
    if matches!(statement.operation, AlterTableOperation::Multiple { .. })
        && session.is_some_and(|session| !session.is_transaction_active())
    {
        atomic_autocommit_alter(
            cassie,
            session.expect("idle session present"),
            statement,
            controls,
        )?;
        return Ok(output);
    }
    let staged_default =
        session.and_then(|session| staged_add_column_default(cassie, session, statement));
    let row_type_identity = cassie
        .catalog
        .get_collection(&statement.table)
        .map(|collection| collection.storage_id);
    super::type_alter::reject_drop_column_in_use(cassie, &statement.table, &statement.operation)?;
    using::comparable_foreign_keys(cassie, &statement.table, &statement.operation)?;
    // Without a transaction the change reaches storage before the catalog.
    // Keep a COMMIT that compares its rows with the catalog out of that gap.
    let _alteration = if session.is_some_and(CassieSession::is_transaction_active) {
        None
    } else {
        Some(cassie.table_alteration.alter(controls)?)
    };
    execute_alter_table_operation(cassie, session, statement, controls)?;
    // The change has taken effect, so nothing that follows may report it as
    // canceled or timed out.
    let _completion = crate::midge::adapter::PublicationControlScope::terminal_completion();
    if let Some(storage_id) = row_type_identity {
        super::type_alter::refresh_relation_row_type(cassie, storage_id)?;
    }
    if let Some(session) = session {
        follow_staged_columns(session, &statement.table, &statement.operation)
            .map_err(QueryError::from)?;
    }
    if let (Some(session), Some((field, default_value))) = (session, staged_default) {
        session
            .apply_literal_default_to_staged_rows(&statement.table, &field, &default_value)
            .map_err(QueryError::from)?;
    }
    if let Some(session) = session {
        match &statement.operation {
            AlterTableOperation::RenameTo { table: next_table } => session
                .rename_transaction_collections(&[(
                    statement.table.as_str().to_owned(),
                    next_table.clone(),
                )])
                .map_err(QueryError::from)?,
            AlterTableOperation::RenameColumn { from, to } => {
                session.rename_transaction_column(statement.table.as_str(), from, to)?;
            }
            _ => {}
        }
    }

    Ok(output)
}

fn atomic_autocommit_alter(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &AlterTableStatement,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    session
        .begin_implicit_transaction_for_operation(session.operation_failure_authority())
        .map_err(QueryError::from)?;
    let result = (|| {
        let database = session
            .current_database()
            .unwrap_or(&cassie.default_database)
            .to_owned();
        let overlay = session.begin_transaction_catalog_overlay(
            &cassie.catalog,
            &database,
            true,
            controls,
        )?;
        let mut working = cassie.clone();
        working.catalog = overlay.clone();
        working.metadata_write_catalog = overlay;
        session.attach_schema_context(&working)?;
        let storage = session.transaction_storage_overlay()?;
        let _storage_scope = cassie
            .midge
            .enter_transactional_ddl_scope(&database, storage, true)?;
        execute_alter_table_operation(&working, Some(session), statement, controls)?;
        if let Some(storage_id) = working
            .catalog
            .get_collection(&statement.table)
            .map(|collection| collection.storage_id)
        {
            super::type_alter::refresh_relation_row_type(&working, storage_id)?;
        }
        follow_staged_columns(session, &statement.table, &statement.operation)?;
        Ok::<_, QueryError>(())
    })();
    if let Err(error) = result {
        let _ = session.rollback_transaction();
        return Err(error);
    }
    cassie.commit_transaction(session).map_err(QueryError::from)
}

fn execute_alter_table_operation(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &AlterTableStatement,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let using_context = using::Context {
        cassie,
        session,
        controls,
    };
    match &statement.operation {
        AlterTableOperation::Multiple { operations } => {
            let mut prepared = using_context
                .prepare(&statement.table, operations)?
                .into_iter();
            let mut preserved = std::collections::BTreeMap::new();
            for operation in operations {
                if matches!(operation, AlterTableOperation::AlterColumnType { .. }) {
                    let using = prepared.next().ok_or_else(|| {
                        QueryError::General(
                            "ALTER COLUMN TYPE preimage was not prepared".to_owned(),
                        )
                    })?;
                    if let AlterTableOperation::AlterColumnType { field, .. } = operation {
                        super::property_graph_dependents::reject_column_change(
                            cassie,
                            &statement.table,
                            field,
                            false,
                        )?;
                        super::view_dependents::reject_column_type_under_views(
                            cassie,
                            &statement.table,
                            field,
                        )?;
                    }
                    using_context.apply_prepared(&statement.table, using, &mut preserved)?;
                    continue;
                }
                execute_alter_table_operation(
                    cassie,
                    session,
                    &AlterTableStatement {
                        table: statement.table.clone(),
                        if_exists: statement.if_exists,
                        operation: operation.clone(),
                    },
                    controls,
                )?;
            }
            Ok(())
        }
        AlterTableOperation::AddColumn {
            field,
            data_type,
            constraints,
            if_not_exists,
        } => add_column::alter_table_add_column(
            cassie,
            session,
            &statement.table,
            &add_column::NewColumn {
                field,
                data_type,
                constraints,
                if_not_exists: *if_not_exists,
            },
        ),
        AlterTableOperation::AddConstraint { constraints } => {
            alter_table_add_constraint(cassie, session, &statement.table, constraints)
        }
        AlterTableOperation::AddUniqueConstraintUsingIndex { .. } => Err(QueryError::General(
            "UNIQUE USING INDEX was not resolved by the SQL binder".to_string(),
        )),
        AlterTableOperation::DropConstraint { name, if_exists } => {
            alter_table_drop_constraint(cassie, &statement.table, name, *if_exists)
        }
        operation @ AlterTableOperation::DropColumn { .. } => {
            alter_table_drop_column(cassie, &statement.table, operation)
        }
        AlterTableOperation::RenameColumn { from, to } => {
            alter_table_rename_column(cassie, &statement.table, from, to)
        }
        AlterTableOperation::RenameTo { table } => {
            alter_table_rename_table(cassie, &statement.table, table)
        }
        AlterTableOperation::SetSchema { schema } => {
            alter_table_set_schema(cassie, session, &statement.table, schema)
        }
        AlterTableOperation::SetAccessMethod { access_method } => {
            access_method_conversion::set_access_method(
                cassie,
                &statement.table,
                access_method,
                controls,
            )
        }
        AlterTableOperation::AlterColumnSetDefault {
            field,
            default_value,
            default_expression,
            default_sequence,
        } => super::sequence_command::alter_column_set_default(
            cassie,
            &statement.table,
            field,
            default_value.clone(),
            default_expression.clone(),
            default_sequence.clone(),
        ),
        operation @ (AlterTableOperation::AlterColumnDropDefault { .. }
        | AlterTableOperation::AlterColumnSetNotNull { .. }
        | AlterTableOperation::AlterColumnStorage { .. }
        | AlterTableOperation::AlterColumnDropNotNull { .. }) => {
            super::column_storage_command::alter_column_flag(
                cassie,
                session,
                &statement.table,
                operation,
            )
        }
        AlterTableOperation::AlterColumnIdentity { field, action } => {
            super::identity_alter::alter_column_identity(cassie, &statement.table, field, action)
        }
        AlterTableOperation::AlterColumnType {
            field,
            data_type,
            using,
        } => {
            let table = &statement.table;
            super::property_graph_dependents::reject_column_change(cassie, table, field, false)?;
            super::view_dependents::reject_column_type_under_views(cassie, table, field)?;
            using_context.apply(table, field, data_type, using)
        }
    }
}

/// Applies to the staged rows what `ALTER TABLE` did to their columns. A
/// single `ADD COLUMN` is covered by [`staged_add_column_default`].
fn follow_staged_columns(
    session: &CassieSession,
    table: &str,
    operation: &AlterTableOperation,
) -> Result<(), cassie_runtime::CassieError> {
    match operation {
        AlterTableOperation::DropColumn { field, .. } => session.drop_staged_column(table, field),
        AlterTableOperation::Multiple { operations } => {
            for operation in operations {
                follow_staged_columns(session, table, operation)?;
                if let AlterTableOperation::AddColumn {
                    field,
                    constraints,
                    if_not_exists: false,
                    ..
                } = operation
                {
                    if let Some(default_value) = literal_default(field, constraints) {
                        session.apply_literal_default_to_staged_rows(
                            table,
                            field,
                            &default_value,
                        )?;
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn literal_default(
    field: &str,
    constraints: &[crate::catalog::FieldConstraint],
) -> Option<serde_json::Value> {
    constraints
        .iter()
        .find(|constraint| {
            crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
        })
        .and_then(|constraint| constraint.default_value.clone())
}

fn staged_add_column_default(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &AlterTableStatement,
) -> Option<(String, serde_json::Value)> {
    if !session.is_transaction_active() {
        return None;
    }
    let AlterTableOperation::AddColumn {
        field,
        constraints,
        if_not_exists,
        ..
    } = &statement.operation
    else {
        return None;
    };
    if *if_not_exists
        && cassie
            .catalog
            .get_schema(&statement.table)
            .is_some_and(|schema| {
                schema.fields.iter().any(|existing| {
                    crate::sql::ColumnIdentifierPath::same_stored_field(&existing.name, field)
                })
            })
    {
        return None;
    }
    literal_default(field, constraints).map(|default_value| (field.clone(), default_value))
}

fn alter_table_add_constraint(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
) -> Result<(), QueryError> {
    let mut additions = constraints.to_vec();
    let mut gated_collections = vec![table.to_string()];
    gated_collections.extend(
        additions
            .iter()
            .filter_map(|constraint| constraint.references_table.clone()),
    );
    cassie
        .midge
        .with_collection_write_gates(&gated_collections, || {
            let existing = cassie.catalog.get_constraints(table);
            schema_constraint_helpers::name_composite_primary_key(table, &mut additions);
            if additions.iter().any(|constraint| constraint.primary_key)
                && existing.iter().any(|constraint| constraint.primary_key)
            {
                return Err(QueryError::General(format!(
                    "multiple primary keys defined on '{table}'"
                )));
            }
            if let Some(message) =
                crate::catalog::conflicting_unique_membership(table, &existing, &additions)
            {
                return Err(QueryError::General(message));
            }
            schema_constraint_helpers::name_constraints(table, &existing, &mut additions)?;
            schema_constraint_helpers::reject_constraint_relation_name_collisions(
                cassie, table, &existing, &additions,
            )?;
            schema_constraint_helpers::assign_constraint_identities(
                cassie,
                table,
                &existing,
                &mut additions,
            )?;
            cassie.validate_existing_check_and_not_null_rows(session, table, &additions)?;
            cassie.validate_existing_foreign_key_rows(session, table, &additions)?;
            let attached_index_name =
                schema_constraint_helpers::validate_constraint_index_attachment(
                    cassie,
                    table,
                    &existing,
                    &mut additions,
                )?;
            let mut merged = existing;
            crate::catalog::merge_constraint_set(&mut merged, additions.clone());
            let mut unique_indexes = constraint_indexes(table, &additions);
            cassie.validate_unique_indexes_for_session(session, table, &unique_indexes)?;
            if let Some(source_index_name) = attached_index_name {
                let constraint_name = additions
                    .iter()
                    .find(|constraint| constraint.unique)
                    .map(|constraint| constraint.unique_constraint_name(table))
                    .ok_or_else(|| {
                        QueryError::General(
                            "UNIQUE USING INDEX has no unique constraint fields".to_string(),
                        )
                    })?;
                let adopted_index = cassie
                    .midge
                    .rename_index_and_constraints_with_held_collection_gate(
                        table,
                        &source_index_name,
                        &constraint_name,
                        merged.as_slice(),
                    )
                    .map_err(QueryError::from)?;
                cassie.catalog.unregister_index(table, &source_index_name);
                cassie.catalog.register_index(adopted_index);
            } else {
                schema_constraint_helpers::publish_constraints(
                    cassie,
                    table,
                    merged.as_slice(),
                    &mut unique_indexes,
                )?;
            }
            cassie.catalog.register_constraints(table, merged);
            for index in unique_indexes {
                cassie.catalog.register_index(index);
            }
            Ok(())
        })
}

/// The indexes that back the primary key and unique `constraints` of `table`.
fn constraint_indexes(
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
) -> Vec<catalog::IndexMeta> {
    let mut indexes = super::primary_key_indexes(table, constraints);
    indexes.extend(crate::catalog::unique_constraint_indexes(
        table,
        constraints,
    ));
    indexes.extend(crate::catalog::composite_primary_key_indexes(
        table,
        constraints,
    ));
    indexes
}

/// Builds `indexes` from the rows of their table, whose write gate is held.
/// The caller registers them once the statement cannot fail any more.
fn build_indexes_with_held_gate(
    cassie: &Cassie,
    indexes: &mut [catalog::IndexMeta],
) -> Result<(), QueryError> {
    for index in indexes {
        super::schema_creation::preserve_or_assign_index_catalog_oid(cassie, index)?;
        cassie
            .midge
            .put_index_with_held_collection_gate(index)
            .map_err(QueryError::from)?;
        super::schema_creation::refresh_jsonb_index_generation(cassie, index)?;
    }
    Ok(())
}

fn has_column(cassie: &Cassie, table: &str, field: &str) -> bool {
    cassie
        .catalog
        .get_schema(table)
        .is_some_and(|schema| schema.fields.iter().any(|stored| stored.name == field))
}

fn alter_table_drop_constraint(
    cassie: &Cassie,
    table: &str,
    name: &str,
    if_exists: bool,
) -> Result<(), QueryError> {
    schema_constraint_helpers::alter_table_drop_constraint(cassie, table, name, if_exists)
}

fn alter_table_drop_column(
    cassie: &Cassie,
    table: &str,
    operation: &AlterTableOperation,
) -> Result<(), QueryError> {
    let AlterTableOperation::DropColumn {
        field,
        cascade,
        if_exists,
    } = operation
    else {
        return Err(QueryError::General("not a DROP COLUMN action".into()));
    };
    let (field, cascade) = (field.as_str(), *cascade);
    if *if_exists && !has_column(cassie, table, field) {
        return Ok(());
    }
    super::property_graph_dependents::reject_column_change(cassie, table, field, cascade)?;
    if !cascade {
        schema_foreign_keys::reject_referenced_column_drop(cassie, table, field)?;
    }
    let dependent_views = super::view_dependents::with_transitive_dependents(
        cassie,
        super::view_dependents::views_using_column(cassie, table, field),
    );
    if !cascade && !dependent_views.is_empty() {
        return Err(dependent_object_error("column", field, &dependent_views));
    }
    let row_schema = cassie.midge.row_schema(table).map_err(QueryError::from)?;
    let dropped_field_id = row_schema
        .fields
        .iter()
        .find(|stored| !stored.retired && stored.name == field)
        .map(|stored| stored.field_id);
    if dropped_field_id.is_some() {
        cassie
            .midge
            .validate_drop_column_index_metadata(table, field)
            .map_err(QueryError::from)?;
    }
    super::sequence_default_dependents::resolve_for_column(cassie, table, field, cascade)?;
    if cascade {
        schema_foreign_keys::drop_referencing_foreign_keys_on_column(cassie, table, field)?;
    }
    for view in dependent_views {
        drop_stored_view(cassie, &view)?;
    }
    let database = crate::catalog::relation_database_name(table)
        .unwrap_or_else(|| cassie.default_database.clone());
    let object_oid = cassie
        .catalog
        .collection_storage_id(table)
        .and_then(crate::catalog::object_identity::normal_oid)
        .ok_or_else(|| {
            QueryError::Cassie(cassie_runtime::CassieError::Unsupported(
                "column comment cleanup requires a stable table catalog identity".to_owned(),
            ))
        })?;
    cassie
        .midge
        .alter_collection_drop_column(table, field)
        .map_err(|error| QueryError::General(error.to_string()))?;
    if let Some(field_id) = dropped_field_id {
        let object_sub_id = i32::try_from(field_id).map_err(|_| {
            QueryError::Cassie(cassie_runtime::CassieError::Unsupported(
                "column attribute number exceeds PostgreSQL int4".to_owned(),
            ))
        })?;
        let address = crate::catalog::ObjectCommentAddress {
            database: database.to_ascii_lowercase(),
            class_oid: 1259,
            object_oid,
            object_sub_id,
        };
        cassie
            .midge
            .delete_object_comment(&address)
            .map_err(QueryError::from)?;
        cassie
            .metadata_write_catalog
            .unregister_object_comment(&address);
    }
    schema_sequence_rename::drop_owned_column_sequences(cassie, table, field)?;
    cassie.catalog.remove_collection_field(table, field);
    unregister_indexes_on_column(cassie, table, field);
    schema_foreign_keys::drop_column_rules(cassie, table, field)?;
    cassie
        .bump_schema_epoch_and_invalidate_query_cache()
        .map_err(QueryError::from)?;
    super::materialized_projection::mark_source_projections_stale(cassie, table)?;
    refresh_table_cardinality_stats(cassie, table)
}

fn unregister_indexes_on_column(cassie: &Cassie, table: &str, field: &str) {
    for index in cassie.catalog.list_indexes(table) {
        if index.references_field(field) {
            cassie
                .catalog
                .unregister_index(&index.collection, &index.name);
        }
    }
    for index in cassie.catalog.list_vector_indexes(table) {
        if crate::sql::ColumnIdentifierPath::same_stored_field(&index.field, field)
            || crate::sql::ColumnIdentifierPath::same_stored_field(&index.source_field, field)
        {
            cassie
                .catalog
                .unregister_vector_index(&index.collection, &index.field);
        }
    }
}

pub(super) fn refresh_table_cardinality_stats(
    cassie: &Cassie,
    table: &str,
) -> Result<(), QueryError> {
    cassie
        .refresh_cardinality_stats(table)
        .map_err(|error| QueryError::General(error.to_string()))
}
