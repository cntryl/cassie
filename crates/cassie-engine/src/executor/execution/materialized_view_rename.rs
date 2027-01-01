//! Same-schema SQL materialized-view rename using existing catalog metadata.
use super::{Cassie, QueryError};
use crate::catalog::Catalog;
use crate::sql::ast::RenameMaterializedViewStatement;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;
use cassie_runtime::QueryResult;

pub(super) fn rename(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &RenameMaterializedViewStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = super::command_output::empty("ALTER MATERIALIZED VIEW", controls)?;
    let Some(new_name) = statement.new_name.as_deref() else {
        // `SET ACCESS METHOD heap`: materialized views are always heap-backed.
        return Ok(output);
    };
    cassie
        .midge
        .with_collection_gates(&[statement.name.clone(), new_name.to_string()], || {
            let mut metadata = cassie
                .catalog
                .get_materialized_projection(&statement.name)
                .filter(|projection| {
                    projection
                        .materialized
                        .as_ref()
                        .is_some_and(crate::catalog::is_sql_materialized_view)
                })
                .ok_or_else(|| CassieError::CollectionNotFound(statement.name.clone()))?;
            cassie.catalog.reject_relation_move_target(new_name)?;
            if cassie.catalog.relation_exists(new_name)
                || cassie.catalog.get_projection_metadata(new_name).is_some()
            {
                return Err(
                    DiagnosticError::new("42P07", "rename destination already exists").into(),
                );
            }
            reject_dependencies(
                &cassie.catalog,
                &statement.name,
                &cassie.default_database,
                cassie.database_catalog_enforced(),
                controls,
            )?;
            if !cassie
                .catalog
                .projection_repair_report_ids(&statement.name)
                .is_empty()
                || !cassie
                    .catalog
                    .projection_comparison_report_ids(&statement.name)
                    .is_empty()
            {
                return Err(DiagnosticError::new(
                    "2BP01",
                    "materialized view has retained projection reports",
                )
                .into());
            }
            controls.check_interruption()?;
            if metadata.projection_id.is_empty() {
                metadata.projection_id.clone_from(&metadata.collection);
            }
            metadata.collection.clone_from(&new_name.to_string());
            if let Some(materialized) = metadata.materialized.as_mut() {
                materialized.name.clone_from(&new_name.to_string());
            }
            cassie
                .midge
                .rename_sql_materialized_view_metadata(&statement.name, &metadata)?;
            if let Some(session) = session.filter(|s| s.is_repeatable_read_write()) {
                session.rename_private_materialized_output(&statement.name, new_name);
            }
            cassie
                .catalog
                .rename_materialized_view_metadata(&statement.name, metadata);
            Ok::<_, CassieError>(())
        })?;
    Ok(output)
}

/// Rebind stored definitions without the old relation before touching storage.
/// This deliberately rejects dependent or unresolvable definitions instead of
/// attempting SQL-text replacement. Original catalog and output remain intact.
fn reject_dependencies(
    catalog: &Catalog,
    previous: &str,
    default_database: &str,
    database_enforced: bool,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let database = crate::catalog::relation_database_name(previous)
        .unwrap_or_else(|| default_database.to_string());
    let renamed = crate::catalog::local_name(previous);
    controls.check_interruption()?;
    let without_previous = catalog.detached_transaction_snapshot();
    without_previous.unregister_projection_metadata(previous);
    let definitions = catalog
        .list_views()
        .into_iter()
        .map(|view| (view.name, view.query))
        .chain(
            catalog
                .list_projection_metadata()
                .into_iter()
                .filter_map(|projection| {
                    projection
                        .materialized
                        .map(|definition| (projection.collection, definition.query))
                }),
        );
    let definitions = definitions
        .chain(
            catalog
                .list_functions()
                .into_iter()
                .map(|routine| (routine.name, routine.body)),
        )
        .chain(
            catalog
                .list_procedures()
                .into_iter()
                .map(|routine| (routine.name, routine.body)),
        );
    for (name, query) in definitions {
        controls.check_interruption()?;
        if !crate::catalog::relation_belongs_to_database(&name, &database) {
            continue;
        }
        // A definition that reads the view names it. Others need not bind: the
        // body of a function is unknown to bind without its parameters.
        if !names_relation(&query, &renamed) {
            continue;
        }
        let schema = crate::catalog::relation_schema_name(&name);
        let context = if database_enforced {
            cassie_binder::BindingContext::scoped(
                database.clone(),
                vec![schema, "public".to_string()],
            )
        } else {
            cassie_binder::BindingContext::unscoped(
                database.clone(),
                vec![schema, "public".to_string()],
            )
        };
        let accepted = crate::sql::parse_statement_in_catalog(&without_previous, &context, &query)
            .is_ok_and(|parsed| {
                crate::sql::binder::bind_with_context(parsed, &without_previous, &context).is_ok()
            });
        controls.check_interruption()?;
        if !accepted {
            return Err(DiagnosticError::new("2BP01", format!("cannot rename materialized view while stored definition '{name}' depends on it or cannot be resolved")).into());
        }
    }
    Ok(())
}

/// Whether `sql` has an identifier that can mean the relation `local`.
fn names_relation(sql: &str, local: &str) -> bool {
    cassie_ddl::sql_text_tokens::tokenize(sql)
        .iter()
        .any(|token| token.identifier(sql).as_deref() == Some(local))
}
