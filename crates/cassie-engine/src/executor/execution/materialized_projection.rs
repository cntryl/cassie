#[path = "materialized_projection/query.rs"]
mod query;
use cassie_maintenance::projections::{identity, output_names};
use query::{
    capture_source_generations, plan_projection_query, projection_binding_context,
    reject_nondeterministic_select, reject_unsupported_sources, without_char_blanks,
};

#[path = "materialized_projection_payload.rs"]
mod payload;
#[path = "materialized_projection_verification.rs"]
mod verification;
pub(crate) use verification::projection_verification_column_definitions;
pub(super) use verification::{verify_projection, verify_projection_state};

pub(super) use super::command_output::empty as empty_command;
#[path = "materialized_projection/read_equivalence.rs"]
mod read_equivalence;
pub(super) use read_equivalence::preserves_base_columns;

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{
    catalog, execute_plan, virtual_views, BatchRow, Cassie, CteContext, FunctionMeta, LogicalPlan,
    QueryError, QueryStatement, Schema,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::RootHashRecord;

#[cfg(test)]
#[path = "materialized_projection/freshness_tests.rs"]
mod freshness_tests;
#[cfg(test)]
#[path = "materialized_projection_test_support.rs"]
pub(super) mod test_support;

pub(super) use super::materialized_projection_maintenance::mark_source_projections_stale;

pub(super) fn reject_write(cassie: &Cassie, relation: &str) -> Result<(), QueryError> {
    if cassie.catalog.is_materialized_projection(relation)
        || cassie
            .catalog
            .materialized_projection_for_output(relation)
            .is_some()
    {
        return Err(QueryError::General(format!(
            "materialized projection '{relation}' is read-only"
        )));
    }
    Ok(())
}

pub(super) fn create_materialized_projection(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &crate::sql::ast::CreateMaterializedProjectionStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    create_materialized_relation(
        cassie,
        session,
        MaterializedRelationSpec {
            name: &statement.name,
            if_not_exists: statement.if_not_exists,
            query: &statement.query,
            options: &statement.options,
            output_columns: &[],
            with_data: true,
            initial_materialization: InitialMaterialization::AfterCatalogPublish,
            require_source_collection: true,
            command_tag: "CREATE MATERIALIZED PROJECTION",
        },
        user_functions,
        controls,
    )
}

pub(super) fn create_materialized_view(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &crate::sql::ast::CreateMaterializedViewStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut options = std::collections::BTreeMap::new();
    options.insert(
        catalog::SQL_MATERIALIZED_VIEW_OPTION.to_string(),
        "true".to_string(),
    );
    create_materialized_relation(
        cassie,
        session,
        MaterializedRelationSpec {
            name: &statement.name,
            if_not_exists: statement.if_not_exists,
            query: &statement.query,
            options: &options,
            output_columns: &statement.columns,
            with_data: statement.with_data,
            initial_materialization: InitialMaterialization::BeforeCatalogPublish,
            require_source_collection: false,
            command_tag: "CREATE MATERIALIZED VIEW",
        },
        user_functions,
        controls,
    )
}

#[derive(Clone, Copy)]
enum InitialMaterialization {
    BeforeCatalogPublish,
    AfterCatalogPublish,
}

#[derive(Clone, Copy)]
struct MaterializedRelationSpec<'a> {
    name: &'a str,
    if_not_exists: bool,
    query: &'a str,
    options: &'a std::collections::BTreeMap<String, String>,
    output_columns: &'a [String],
    with_data: bool,
    initial_materialization: InitialMaterialization,
    require_source_collection: bool,
    command_tag: &'a str,
}

fn create_materialized_relation(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    spec: MaterializedRelationSpec<'_>,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let MaterializedRelationSpec {
        name,
        if_not_exists,
        query,
        options,
        output_columns,
        with_data,
        initial_materialization,
        require_source_collection,
        command_tag,
    } = spec;
    if if_not_exists && cassie.catalog.relation_exists(name) {
        return empty_command(command_tag, controls);
    }
    if cassie.catalog.relation_exists(name) || virtual_views::schema(name).is_some() {
        return Err(QueryError::General(format!(
            "relation '{name}' already exists"
        )));
    }

    let context = projection_binding_context(cassie, session, Some(name));
    let mut build = plan_projection_query(cassie, query, None, &context)?;
    reject_unsupported_sources(cassie, &build.source_collections, require_source_collection)?;
    reject_nondeterministic_select(&build.select, user_functions)?;
    let names = leading_column_names(cassie, &context, query, output_columns, &build.schema)?;
    rename_output_schema(&mut build.schema, &names)?;

    let mut metadata = catalog::ProjectionMeta::materialized(catalog::MaterializedProjectionSpec {
        name: name.to_string(),
        query: query.to_string(),
        source_collections: build.source_collections,
        output_schema: build.schema,
        options: options.clone(),
        schema_epoch: cassie.catalog.version(),
        definition_fingerprint: identity::definition_fingerprint(query),
        created_ms: now_ms(),
    });
    if let Some(definition) = &metadata.materialized {
        cassie
            .midge
            .require_definition_version(definition.definition_semantics_version)
            .map_err(QueryError::from)?;
    }
    let mut output = empty_command(command_tag, controls)?;
    let build_before_publish = with_data
        && matches!(
            initial_materialization,
            InitialMaterialization::BeforeCatalogPublish
        );
    let created = cassie.midge.with_collection_gates(
        &[name.to_string()],
        || -> Result<bool, QueryError> {
            if if_not_exists && cassie.catalog.relation_exists(name) {
                return Ok(false);
            }
            if cassie.catalog.relation_exists(name) || virtual_views::schema(name).is_some() {
                return Err(QueryError::General(format!(
                    "relation '{name}' already exists"
                )));
            }

            if build_before_publish {
                let built = build_active_version(cassie, &mut metadata, user_functions, controls)
                    .and_then(|count| super::command_output::counted("SELECT", count, controls));
                match built {
                    Ok(result) => output = result,
                    Err(error) => {
                        discard_unpublished_output(cassie, &metadata);
                        return Err(error);
                    }
                }
            }

            if let Some(output) = metadata.active_output_collection() {
                if let Some(session) = session {
                    session.retain_private_materialized_output(
                        &cassie.midge,
                        &cassie.default_database,
                        name,
                        output,
                        controls,
                    )?;
                }
            }
            if let Err(error) = cassie.midge.put_projection_metadata(&metadata) {
                if build_before_publish {
                    discard_unpublished_output(cassie, &metadata);
                }
                return Err(QueryError::General(error.to_string()));
            }
            cassie.catalog.register_projection_metadata(metadata);
            Ok(true)
        },
    )?;
    if !created {
        return Ok(output);
    }
    if with_data
        && matches!(
            initial_materialization,
            InitialMaterialization::AfterCatalogPublish
        )
    {
        refresh_materialized_projection_data(cassie, name, user_functions, controls, &[])?;
    }
    Ok(output)
}

fn discard_unpublished_output(cassie: &Cassie, metadata: &catalog::ProjectionMeta) {
    for version in &metadata.versions {
        if cassie
            .midge
            .collection_schema(&version.output_collection)
            .is_some()
        {
            if let Err(error) = cassie.midge.drop_collection(&version.output_collection) {
                tracing::warn!(
                    collection = version.output_collection.as_str(),
                    error = error.to_string().as_str(),
                    "failed to discard an unpublished materialized-view output collection"
                );
            }
        }
        let _ = cassie
            .catalog
            .unregister_collection(&version.output_collection);
    }
}

/// The names of all columns of a view with the column list `listed`. A shorter
/// list names the first columns that PostgreSQL shows; the others, and a hidden
/// row identity, keep theirs.
fn leading_column_names(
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

fn rename_output_schema(schema: &mut Schema, column_names: &[String]) -> Result<(), QueryError> {
    output_names::apply_column_names(schema, column_names).map_err(QueryError::General)
}

pub(super) fn refresh_materialized_projection(
    cassie: &Cassie,
    name: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("REFRESH MATERIALIZED PROJECTION", controls)?;
    refresh_materialized_projection_data(cassie, name, user_functions, controls, &[])?;
    Ok(output)
}

pub(super) fn refresh_materialized_view(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &crate::sql::ast::RefreshMaterializedViewStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("REFRESH MATERIALIZED VIEW", controls)?;
    require_sql_materialized_view(cassie, &statement.name)?;
    let gated_name = statement.name.clone();
    cassie.midge.with_collection_gates(
        std::slice::from_ref(&gated_name),
        || -> Result<(), QueryError> {
            if statement.with_data {
                super::materialized_view_concurrent::refresh_materialized_view_versioned(
                    cassie,
                    session,
                    &statement.name,
                    user_functions,
                    controls,
                    false,
                )?;
            } else {
                clear_materialized_view_data(cassie, &statement.name)?;
            }
            Ok(())
        },
    )?;
    Ok(output)
}

fn clear_materialized_view_data(cassie: &Cassie, name: &str) -> Result<(), QueryError> {
    let mut metadata = sql_materialized_view_metadata(cassie, name)?;
    if let Some(active) = metadata.active_version.take() {
        if let Some(version) = metadata
            .versions
            .iter_mut()
            .find(|version| version.version_id == active)
        {
            version.state = catalog::ProjectionVersionState::Retired;
            version.retired_ms = Some(now_ms());
        }
    }
    metadata.freshness = catalog::ProjectionFreshness::Unknown;
    metadata.rebuild_state = catalog::ProjectionRebuildState::Idle;
    metadata.verification = catalog::ProjectionRebuildVerificationMeta::default();
    if let Some(materialized) = metadata.materialized.as_mut() {
        materialized.state = catalog::MaterializedProjectionState::Building;
    }
    persist_projection_metadata(cassie, metadata)
}

pub(super) fn refresh_materialized_projection_data(
    cassie: &Cassie,
    name: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    repair_collections: &[String],
) -> Result<(), QueryError> {
    cassie.with_projection_publication(
        name,
        || controls.check_interruption().map_err(QueryError::from),
        || {
            let refresh =
                || refresh_materialized_projection_gated(cassie, name, user_functions, controls);
            if repair_collections.is_empty() {
                refresh()
            } else {
                cassie.midge.with_collection_write_gates_interruptible(
                    repair_collections,
                    || controls.check_interruption().map_err(QueryError::from),
                    refresh,
                )
            }
        },
    )
}

fn refresh_materialized_projection_gated(
    cassie: &Cassie,
    name: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let mut metadata = cassie
        .catalog
        .get_materialized_projection(name)
        .ok_or_else(|| {
            QueryError::General(format!("materialized projection '{name}' does not exist"))
        })?;
    refuse_older_definition(cassie, &metadata)?;
    set_projection_building(cassie, &mut metadata)?;

    match build_active_version(cassie, &mut metadata, user_functions, controls) {
        Ok(_) => {
            cassie
                .runtime
                .record_materialized_projection_refresh(metadata.collection.clone());
            persist_projection_metadata(cassie, metadata)?;
            Ok(())
        }
        Err(error) => {
            metadata.freshness = catalog::ProjectionFreshness::Failed;
            metadata.rebuild_state = catalog::ProjectionRebuildState::Failed;
            metadata.last_error = Some(error.to_string());
            if let Some(materialized) = metadata.materialized.as_mut() {
                materialized.state = catalog::MaterializedProjectionState::Failed;
            }
            let _ = persist_projection_metadata(cassie, metadata);
            Err(error)
        }
    }
}

pub(super) fn drop_materialized_projection(
    cassie: &Cassie,
    name: &str,
    if_exists: bool,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    drop_materialized_relation(
        cassie,
        name,
        if_exists,
        "DROP MATERIALIZED PROJECTION",
        controls,
    )
}

pub(super) fn drop_materialized_view(
    cassie: &Cassie,
    statement: &crate::sql::ast::DropMaterializedViewStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if !is_sql_materialized_view(cassie, &statement.name) {
        if statement.if_exists {
            return empty_command("DROP MATERIALIZED VIEW", controls);
        }

        return Err(QueryError::General(format!(
            "materialized view '{}' does not exist",
            statement.name
        )));
    }
    drop_materialized_relation(
        cassie,
        &statement.name,
        statement.if_exists,
        "DROP MATERIALIZED VIEW",
        controls,
    )
}

pub(super) fn drop_materialized_relations_in_schema(
    cassie: &Cassie,
    schema: &str,
) -> Result<(), QueryError> {
    for metadata in cassie
        .catalog
        .list_projection_metadata()
        .into_iter()
        .filter(|metadata| {
            metadata
                .materialized
                .as_ref()
                .is_some_and(catalog::is_sql_materialized_view)
                && super::schema_command::schema_namespace_command::object_in_schema(
                    &metadata.collection,
                    schema,
                )
        })
    {
        cassie
            .midge
            .with_collection_gates(std::slice::from_ref(&metadata.collection), || {
                drop_materialized_projection_gated(cassie, &metadata.collection, &metadata)
            })?;
    }
    Ok(())
}

fn require_sql_materialized_view(cassie: &Cassie, name: &str) -> Result<(), QueryError> {
    if is_sql_materialized_view(cassie, name) {
        Ok(())
    } else {
        Err(QueryError::General(format!(
            "materialized view '{name}' does not exist"
        )))
    }
}

fn is_sql_materialized_view(cassie: &Cassie, name: &str) -> bool {
    cassie
        .catalog
        .get_materialized_projection(name)
        .is_some_and(|projection| {
            projection
                .materialized
                .as_ref()
                .is_some_and(catalog::is_sql_materialized_view)
        })
}

fn sql_materialized_view_metadata(
    cassie: &Cassie,
    name: &str,
) -> Result<catalog::ProjectionMeta, QueryError> {
    cassie
        .catalog
        .get_materialized_projection(name)
        .filter(|projection| {
            projection
                .materialized
                .as_ref()
                .is_some_and(catalog::is_sql_materialized_view)
        })
        .ok_or_else(|| QueryError::General(format!("materialized view '{name}' does not exist")))
}

fn drop_materialized_relation(
    cassie: &Cassie,
    name: &str,
    if_exists: bool,
    command_tag: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let Some(metadata) = cassie.catalog.get_materialized_projection(name) else {
        if if_exists {
            return empty_command(command_tag, controls);
        }
        return Err(QueryError::General(format!(
            "materialized relation '{name}' does not exist"
        )));
    };

    let output = empty_command(command_tag, controls)?;
    // Storage and catalog removal use exact keys, so drop the stored projection
    // name rather than the name as it was typed.
    let projection = metadata.collection.clone();
    cassie
        .midge
        .with_collection_gates(std::slice::from_ref(&projection), || {
            drop_materialized_projection_gated(cassie, &projection, &metadata)
        })?;
    Ok(output)
}

/// Removes one materialized projection while holding its catalog gate, so the
/// reports read from the catalog cannot change before they are deleted.
///
/// Stored reports go first: if their deletion fails, the projection, its
/// versions, and its outputs are all still intact. Leftover output collections
/// are recoverable, so they are dropped last and their failures are reported.
fn drop_materialized_projection_gated(
    cassie: &Cassie,
    projection: &str,
    metadata: &catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    let repair_reports = cassie.catalog.projection_repair_report_ids(projection);
    let comparison_reports = cassie.catalog.projection_comparison_report_ids(projection);
    cassie
        .midge
        .delete_projection_reports(&repair_reports, &comparison_reports)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .midge
        .delete_projection_metadata(projection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .catalog
        .unregister_projection_repair_reports(&repair_reports);
    cassie
        .catalog
        .unregister_projection_comparison_reports(&comparison_reports);
    cassie.catalog.unregister_projection_metadata(projection);
    for version in &metadata.versions {
        if let Err(error) = cassie.midge.drop_collection(&version.output_collection) {
            tracing::warn!(
                collection = version.output_collection.as_str(),
                error = error.to_string().as_str(),
                "dropping a materialized projection left its version output collection behind"
            );
        }
        let _ = cassie
            .catalog
            .unregister_collection(&version.output_collection);
    }
    Ok(())
}

pub(super) fn alter_materialized_projection(
    cassie: &Cassie,
    statement: &crate::sql::ast::AlterMaterializedProjectionStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    match &statement.operation {
        crate::sql::ast::AlterMaterializedProjectionOperation::BuildVersion => {
            super::materialized_projection_versions::build_projection_version(
                cassie,
                None,
                &statement.name,
                user_functions,
                controls,
            )
        }
        crate::sql::ast::AlterMaterializedProjectionOperation::ActivateVersion {
            version_id,
            unsafe_override,
        } => activate_projection_version(
            cassie,
            &statement.name,
            version_id,
            *unsafe_override,
            controls,
        ),
    }
}

pub(super) fn activate_projection_version(
    cassie: &Cassie,
    name: &str,
    version_id: &str,
    unsafe_override: bool,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut metadata = cassie
        .catalog
        .get_materialized_projection(name)
        .ok_or_else(|| {
            QueryError::General(format!("materialized projection '{name}' does not exist"))
        })?;
    let Some(target_index) = metadata
        .versions
        .iter()
        .position(|version| version.version_id == version_id)
    else {
        return Err(QueryError::General(format!(
            "projection version '{version_id}' does not exist"
        )));
    };
    let target_state = metadata.versions[target_index].state.clone();
    if !matches!(
        target_state,
        catalog::ProjectionVersionState::Built | catalog::ProjectionVersionState::Active
    ) {
        return Err(QueryError::General(format!(
            "projection version '{version_id}' is not built"
        )));
    }
    let target_verification = metadata.versions[target_index].verification.state.clone();
    if !unsafe_override
        && !matches!(
            target_verification,
            catalog::ProjectionVerificationState::Verified
                | catalog::ProjectionVerificationState::Skipped
                | catalog::ProjectionVerificationState::Unknown
        )
    {
        metadata.swap = catalog::ProjectionSwapMeta {
            target_version_id: Some(version_id.to_string()),
            previous_version_id: metadata.active_version.clone(),
            swapped_at_ms: None,
            unsafe_override: false,
            last_error: Some(format!(
                "projection version '{version_id}' verification state is {}",
                target_verification.as_str()
            )),
        };
        persist_projection_metadata(cassie, metadata)?;
        return Err(QueryError::General(format!(
            "projection version '{version_id}' is not verified"
        )));
    }

    let output = empty_command("ALTER MATERIALIZED PROJECTION", controls)?;
    let previous = metadata.active_version.clone();
    for version in &mut metadata.versions {
        if version.version_id == version_id {
            version.state = catalog::ProjectionVersionState::Active;
            version.activated_ms = Some(now_ms());
        } else if Some(&version.version_id) == previous.as_ref() {
            version.state = catalog::ProjectionVersionState::Retired;
            version.retired_ms = Some(now_ms());
        }
    }
    metadata.active_version = Some(version_id.to_string());
    metadata.freshness = catalog::ProjectionFreshness::Fresh;
    metadata.swap = catalog::ProjectionSwapMeta {
        target_version_id: Some(version_id.to_string()),
        previous_version_id: previous,
        swapped_at_ms: Some(now_ms()),
        unsafe_override,
        last_error: None,
    };
    #[cfg(test)]
    test_support::cancel_activation_before_publication_if_armed();
    crate::executor::check_projection_activation_failure_point()
        .map_err(|error| QueryError::General(error.to_string()))?;
    controls.check_interruption()?;
    persist_projection_metadata(cassie, metadata)?;
    #[cfg(test)]
    test_support::cancel_activation_after_publication_if_armed();
    cassie.runtime.record_projection_swap(name.to_string());
    cassie
        .runtime
        .record_projection_activation_write(name.to_string());
    Ok(output)
}

fn build_active_version(
    cassie: &Cassie,
    metadata: &mut catalog::ProjectionMeta,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<u64, QueryError> {
    let active = metadata
        .active_version
        .clone()
        .or_else(|| {
            metadata
                .versions
                .first()
                .map(|version| version.version_id.clone())
        })
        .ok_or_else(|| QueryError::General("projection has no versions".into()))?;
    let count = build_specific_version(cassie, None, metadata, &active, user_functions, controls)?;
    activate_built_version(metadata, &active);
    Ok(count)
}

pub(super) fn build_specific_version(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    metadata: &mut catalog::ProjectionMeta,
    version_id: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<u64, QueryError> {
    let materialized = metadata.materialized.clone().ok_or_else(|| {
        QueryError::General(format!(
            "materialized projection '{}' is missing definition",
            metadata.collection
        ))
    })?;
    let context = projection_binding_context(cassie, None, Some(&metadata.collection));
    let mut build = plan_projection_query(
        cassie,
        &materialized.query,
        Some(&materialized.output_schema),
        &context,
    )?;
    rename_rebuilt_output(&mut build.schema, &materialized.output_schema)?;
    let output_collection = metadata
        .versions
        .iter()
        .find(|version| version.version_id == version_id)
        .map(|version| version.output_collection.clone())
        .ok_or_else(|| {
            QueryError::General(format!("projection version '{version_id}' does not exist"))
        })?;
    // The defining SELECT and evidence use the same data snapshot. Output
    // and index writes then resume under the caller's DDL scope.
    let (rows, source_generations) = {
        let read_controls = super::plan_needs_statement_data(&build.logical)
            .then(|| {
                super::entrypoints::statement_read_controls_for_database(
                    cassie,
                    session,
                    &context.database,
                    controls,
                )
            })
            .transpose()?;
        let _read = read_controls
            .as_ref()
            .map(super::entrypoints::enter_statement_read);
        let rows = execute_plan(
            cassie,
            session,
            &build.logical,
            &mut CteContext::new(),
            user_functions,
            &[],
            read_controls.as_ref().unwrap_or(controls),
        )?;
        #[cfg(test)]
        freshness_tests::after_defining_scan();
        let source_generations = read_controls
            .as_ref()
            .and_then(|_| capture_source_generations(cassie, session, &build.source_collections));
        (rows, source_generations)
    };
    let root = replace_output_rows(cassie, &output_collection, &build, rows, controls)?;
    cassie
        .runtime
        .record_materialized_projection_build(metadata.collection.clone());
    let verification = verify_rebuilt_output(
        &metadata.collection,
        version_id,
        materialized.definition_fingerprint,
        &root,
    );

    if let Some(version) = metadata
        .versions
        .iter_mut()
        .find(|version| version.version_id == version_id)
    {
        version.state = catalog::ProjectionVersionState::Built;
        version.last_error = None;
        version.verification = verification.clone();
        version.source_generations = source_generations;
    }
    if let Some(materialized) = metadata.materialized.as_mut() {
        materialized.output_schema = build.schema;
        materialized.state = catalog::MaterializedProjectionState::Ready;
        materialized.last_built_ms = Some(now_ms());
    }
    metadata.rebuild_state = catalog::ProjectionRebuildState::Idle;
    if metadata
        .active_version
        .as_deref()
        .is_none_or(|active| active == version_id)
    {
        metadata.freshness = catalog::ProjectionFreshness::Fresh;
    }
    metadata.hashes = cassie
        .midge
        .projection_hash_summary(&output_collection)
        .map_err(|error| QueryError::General(error.to_string()))?
        .unwrap_or_default();
    metadata.hashes.root.projection_version_id = Some(version_id.to_string());
    metadata.verification = verification;
    metadata.last_error = None;
    metadata.lag = 0;
    cassie.runtime.record_projection_rebuild_verification(
        metadata.collection.clone(),
        metadata.verification.state != catalog::ProjectionVerificationState::Verified,
    );
    Ok(root.row_count)
}

fn rename_rebuilt_output(schema: &mut Schema, stored: &Schema) -> Result<(), QueryError> {
    let output_columns = stored
        .fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    rename_output_schema(schema, &output_columns)
}

fn verify_rebuilt_output(
    projection: &str,
    version_id: &str,
    definition_fingerprint: u64,
    root: &cassie_storage::adapter::RootHashRecord,
) -> catalog::ProjectionRebuildVerificationMeta {
    let completed_ms = Some(now_ms());
    let mut metadata = catalog::ProjectionRebuildVerificationMeta {
        state: catalog::ProjectionVerificationState::Verified,
        started_ms: completed_ms,
        completed_ms,
        mismatch_count: 0,
        unverifiable_ranges: 0,
        failure_reason: None,
    };
    if root.algorithm != "cassie-fnv128" || root.digest_length != 16 {
        metadata.state = catalog::ProjectionVerificationState::Incompatible;
        metadata.failure_reason = Some("incompatible projection root hash metadata".to_string());
    } else if root.state == cassie_storage::adapter::StoredHashState::Incomplete
        || root.state == cassie_storage::adapter::StoredHashState::Stale
    {
        metadata.state = catalog::ProjectionVerificationState::Failed;
        metadata.unverifiable_ranges = root.range_count;
        metadata.failure_reason = Some("projection root hash is not current".to_string());
    } else if definition_fingerprint == 0 || projection.is_empty() || version_id.is_empty() {
        metadata.state = catalog::ProjectionVerificationState::Unverifiable;
        metadata.failure_reason = Some("projection target identity is incomplete".to_string());
    }
    metadata
}

fn activate_built_version(metadata: &mut catalog::ProjectionMeta, version_id: &str) {
    let previous = metadata.active_version.clone();
    for version in &mut metadata.versions {
        if version.version_id == version_id {
            version.state = catalog::ProjectionVersionState::Active;
            version.activated_ms = Some(now_ms());
        } else if Some(&version.version_id) == previous.as_ref() {
            version.state = catalog::ProjectionVersionState::Retired;
            version.retired_ms = Some(now_ms());
        }
    }
    metadata.active_version = Some(version_id.to_string());
}

/// Refuses to compute the rows of a definition of an earlier version whose
/// column alias lists read other columns now.
pub(super) fn refuse_older_definition(
    cassie: &Cassie,
    metadata: &catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    let Some(definition) = &metadata.materialized else {
        return Ok(());
    };
    let context = projection_binding_context(cassie, None, Some(&metadata.collection));
    crate::sql::binder::check_projection(definition, &cassie.catalog, &context)
        .map_err(QueryError::Cassie)
}

fn set_projection_building(
    cassie: &Cassie,
    metadata: &mut catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    metadata.freshness = catalog::ProjectionFreshness::Rebuilding;
    metadata.rebuild_state = catalog::ProjectionRebuildState::Rebuilding;
    metadata.verification.state = catalog::ProjectionVerificationState::Pending;
    if let Some(materialized) = metadata.materialized.as_mut() {
        materialized.state = catalog::MaterializedProjectionState::Building;
    }
    persist_projection_metadata(cassie, metadata.clone())
}

pub(super) fn persist_projection_metadata(
    cassie: &Cassie,
    metadata: catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    cassie
        .midge
        .put_projection_metadata(&metadata)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_projection_metadata(metadata);
    Ok(())
}

struct ProjectionBuildPlan {
    logical: LogicalPlan,
    select: crate::sql::ast::SelectStatement,
    schema: Schema,
    /// The outputs that are stored as another type than the query gives them.
    retyped: Vec<usize>,
    source_collections: Vec<String>,
}

fn replace_output_rows(
    cassie: &Cassie,
    output_collection: &str,
    build: &ProjectionBuildPlan,
    rows: Vec<BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<RootHashRecord, QueryError> {
    let rows = without_char_blanks(rows, &build.retyped);
    crate::executor::projection_refresh_hooks::pause_before_materialized_projection_replace();
    let gated_collection = output_collection.to_string();
    cassie
        .midge
        .with_collection_write_gates(std::slice::from_ref(&gated_collection), || {
            replace_output_rows_gated(cassie, output_collection, &build.schema, rows, controls)
        })
}

fn replace_output_rows_gated(
    cassie: &Cassie,
    output_collection: &str,
    schema: &Schema,
    rows: Vec<BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<RootHashRecord, QueryError> {
    let mut output_rows = payload::encode(rows, schema, controls)?;

    if cassie.midge.collection_schema(output_collection).is_some() {
        let _ = cassie.midge.drop_collection(output_collection);
        let _ = cassie.catalog.unregister_collection(output_collection);
        crate::executor::projection_refresh_hooks::pause_after_materialized_projection_drop();
    }
    cassie
        .midge
        .create_collection(output_collection, schema.clone())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_collection(
        output_collection,
        schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect(),
    );

    let (report, root) = output_rows.publish_with(|documents| {
        cassie
            .midge
            .write_fresh_projection_output_rows(output_collection, documents)
            .map_err(|error| QueryError::General(error.to_string()))
    })?;
    cassie.runtime.record_projection_rebuild_writes(
        output_collection.to_string(),
        report.stats.row_puts,
        report.stats.batch_flushes,
    );
    Ok(root)
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}
