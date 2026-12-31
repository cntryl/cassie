use super::command_output::empty as empty_command;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::app::CassieSession;

use crate::catalog::{
    MaintenanceDebtMeta, RollupAggregateMeta, RollupDefinition, RollupMeta, RollupState,
};
use crate::executor::batch::{self, Batch, BatchRow};
use crate::sql::ast::{Expr, FunctionCall, QuerySource, SelectItem};
use crate::types::{DataType, FieldSchema, Schema, Value};

use super::source::{legacy_rollup_aggregate_alias, legacy_rollup_expression_key};
use super::{
    aggregate_exec, check_timeout, filter, projection, projection_handoff::ProjectionOutputMemory,
    scan, sort, Cassie, FunctionMeta, LogicalPlan, QueryError,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::check_rollup_maintenance_failure_point;
use cassie_storage::adapter::documents::RollupSourceChangeReport;
use cassie_storage::adapter::time_series_indexes::RollupSourceRead;
use cassie_storage::adapter::QueryStorageRequest;

#[path = "rollups/bounded.rs"]
mod bounded;
#[cfg(test)]
#[path = "rollups/bounded_tests.rs"]
mod bounded_tests;
#[path = "rollups/incremental.rs"]
mod incremental;
#[path = "rollups/matching.rs"]
mod matching;
#[path = "rollups/output_order.rs"]
mod output_order;
#[path = "rollups/publication.rs"]
mod publication;
use cassie_maintenance::rollup_expression;
use cassie_maintenance::rollups::{aggregate_type, definition, row_identity};
use matching::{eligible_plan_shape, matching_rollup};
use publication::{ensure_source_generation, publish_rollup_rows};
#[path = "rollup_payload.rs"]
mod rollup_payload;

impl Cassie {
    /// Resolves source ownership across the embedded catalog and Midge names.
    pub(crate) fn rollups_for_source(&self, source: &str) -> Vec<RollupMeta> {
        if self.database_catalog_enforced() {
            return self.catalog.list_rollups_for_source(source);
        }
        let source = self.midge.canonical_collection_name(source);
        self.catalog
            .list_rollups()
            .into_iter()
            .filter(|rollup| {
                self.midge
                    .canonical_collection_name(&rollup.source_collection)
                    == source
            })
            .collect()
    }
}

pub(super) fn create_rollup(
    cassie: &Cassie,
    statement: &crate::sql::ast::CreateRollupStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output_collection = crate::catalog::output_collection_name(&statement.name);
    cassie.midge.with_transaction_write_gates(
        std::slice::from_ref(&output_collection),
        false,
        &controls.storage_request(),
        || create_rollup_gated(cassie, statement, user_functions, controls),
    )
}

fn create_rollup_gated(
    cassie: &Cassie,
    statement: &crate::sql::ast::CreateRollupStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if statement.if_not_exists && cassie.catalog.get_rollup(&statement.name).is_some() {
        return empty_command("CREATE ROLLUP", controls);
    }

    let meta = metadata_from_statement(cassie, statement, user_functions)?;
    ensure_current_rollup_format(&meta)?;
    cassie
        .midge
        .require_definition_version(meta.definition_semantics_version)
        .map_err(QueryError::from)?;
    let source = cassie
        .midge
        .begin_rollup_source_read(&meta.source_collection)?;
    let rows = build_rollup_rows(cassie, &meta, user_functions, controls)?;
    let rows = rollup_payload::serialize(rows, &rollup_schema(cassie, &meta), controls)?;
    ensure_source_generation(cassie, &meta, &source)?;

    let output = empty_command("CREATE ROLLUP", controls)?;
    controls.check_interruption()?;
    source.publish_building(&meta)?;
    cassie.catalog.register_rollup(meta.clone());
    if let Err(error) = publish_rollup_rows(cassie, meta.clone(), rows, &source, None, controls) {
        if let Err(cleanup_error) = drop_rollup_data(cassie, &meta.name, false) {
            return Err(QueryError::General(format!(
                "rollup build failed: {error}; cleanup failed: {cleanup_error}"
            )));
        }
        return Err(error);
    }
    Ok(output)
}

pub(super) fn refresh_rollup(
    cassie: &Cassie,
    name: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("REFRESH ROLLUP", controls)?;
    refresh_rollup_data(cassie, name, user_functions, controls)?;
    Ok(output)
}

fn refresh_rollup_data(
    cassie: &Cassie,
    name: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let meta = cassie
        .catalog
        .get_rollup(name)
        .ok_or_else(|| QueryError::General(format!("rollup '{name}' does not exist")))?;
    let source = cassie
        .midge
        .begin_rollup_source_read(&meta.source_collection)?;
    refresh_rollup_from_source(cassie, &meta, &source, user_functions, controls)
}

fn refresh_rollup_from_source(
    cassie: &Cassie,
    meta: &RollupMeta,
    source: &RollupSourceRead<'_>,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let name = &meta.name;
    ensure_current_rollup_format(meta)?;
    crate::sql::definition_guard::rollup(meta).map_err(QueryError::from)?;
    ensure_source_generation(cassie, meta, source)?;
    let plan = build_rollup_refresh_plan(meta)?;
    let (rows, projection_memory) = if let Some(batches) =
        bounded::try_aggregate(cassie, meta, &plan, user_functions, controls)?
    {
        let (projected, memory) =
            project_rollup_batches(batches, &plan, None, user_functions, controls)?;
        (batch::flatten_batches(projected), Some(memory))
    } else {
        (
            build_rollup_rows_for_plan(cassie, &plan, user_functions, controls)?,
            None,
        )
    };
    let rows = rollup_payload::serialize(rows, &rollup_schema(cassie, meta), controls)?;
    // Serialized rows carry their own leases through publication.
    drop(projection_memory);
    ensure_source_generation(cassie, meta, source)?;
    let current_meta = cassie
        .catalog
        .get_rollup(name)
        .ok_or_else(|| QueryError::General(format!("rollup '{name}' does not exist")))?;
    ensure_current_rollup_format(&current_meta)?;
    if !same_rollup_definition(meta, &current_meta) {
        return Err(QueryError::General(format!(
            "rollup '{name}' definition changed while refresh was being prepared; retry refresh"
        )));
    }
    publish_rollup_rows(
        cassie,
        current_meta,
        rows,
        source,
        Some(user_functions),
        controls,
    )?;
    Ok(())
}

fn ensure_current_rollup_format(meta: &RollupMeta) -> Result<(), QueryError> {
    definition::ensure_current_format(meta).map_err(QueryError::General)
}

fn same_rollup_definition(left: &RollupMeta, right: &RollupMeta) -> bool {
    definition::same_definition(left, right)
}

pub(super) fn drop_rollup(
    cassie: &Cassie,
    name: &str,
    if_exists: bool,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("DROP ROLLUP", controls)?;
    drop_rollup_data(cassie, name, if_exists)?;
    Ok(output)
}

fn drop_rollup_data(cassie: &Cassie, name: &str, if_exists: bool) -> Result<(), QueryError> {
    let Some(meta) = cassie.catalog.get_rollup(name) else {
        if if_exists {
            return Ok(());
        }
        return Err(QueryError::General(format!(
            "rollup '{name}' does not exist"
        )));
    };
    cassie
        .midge
        .with_collection_gates(std::slice::from_ref(&meta.output_collection), || {
            let Some(current_meta) = cassie.catalog.get_rollup(name) else {
                if if_exists {
                    return Ok(());
                }
                return Err(QueryError::General(format!(
                    "rollup '{name}' does not exist"
                )));
            };
            let _ = cassie
                .midge
                .drop_collection(&current_meta.output_collection);
            let _ = cassie
                .catalog
                .unregister_collection(&current_meta.output_collection);
            cassie
                .midge
                .delete_rollup(&current_meta.name)
                .map_err(|error| QueryError::General(error.to_string()))?;
            cassie.catalog.unregister_rollup(&current_meta.name);
            Ok(())
        })
}

pub(super) fn refresh_rollups_for_source(
    cassie: &Cassie,
    source: &str,
    report: &RollupSourceChangeReport,
    acknowledged: Option<(u64, Option<u64>)>,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    replayable_local_buffered: bool,
) -> Result<(), QueryError> {
    let rollups = cassie.rollups_for_source(source);
    let source_read = (!rollups.is_empty())
        .then(|| cassie.midge.begin_rollup_source_read(source))
        .transpose()?;
    let generation = source_read.as_ref().map_or_else(
        || cassie.midge.committed_collection_generation(source),
        |read| Ok(read.generation()),
    )?;
    if let (Some((identity, expected)), Some(read)) = (acknowledged, &source_read) {
        if identity != read.relation_id() || expected.is_some_and(|target| target != generation) {
            return Ok(());
        }
    }
    let no_report = RollupSourceChangeReport::default();
    let report = if acknowledged
        .and_then(|(_, generation)| generation)
        .is_some()
    {
        report
    } else {
        &no_report
    };
    let refresh = check_rollup_maintenance_failure_point()
        .map_err(QueryError::from)
        .and_then(|()| {
            if let Some(read) = &source_read {
                for rollup in rollups {
                    if !incremental::try_refresh_rollup(cassie, &rollup, report, read, controls)? {
                        refresh_rollup_from_source(
                            cassie,
                            &rollup,
                            read,
                            user_functions,
                            controls,
                        )?;
                    }
                }
            }
            Ok(())
        });
    match refresh {
        Ok(()) => {
            let _ = if let Some(read) = &source_read {
                read.clear_debt()
            } else if replayable_local_buffered {
                cassie
                    .midge
                    .clear_rollup_maintenance_debt_if_present(source, generation)
            } else {
                cassie
                    .midge
                    .clear_rollup_maintenance_debt(source, generation)
            };
            let _ = sync_rollup_debt_catalog(cassie, source);
        }
        Err(error) => {
            let _ = if let Some(read) = &source_read {
                read.record_failure()
            } else {
                let storage_error = cassie_storage::StorageError::Execution(error.to_string());
                cassie
                    .midge
                    .record_rollup_maintenance_failure(source, generation, &storage_error)
            };
            let _ = sync_rollup_debt_catalog(cassie, source);
        }
    }
    Ok(())
}

pub(super) fn try_execute_rollup_query(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if !eligible_plan_shape(plan) {
        return Ok(None);
    }
    let QuerySource::Collection(source) = &plan.source else {
        return Ok(None);
    };

    // A rollup holds committed rows only: a session with uncommitted changes to
    // the source must read the table, whichever write path staged them.
    if super::entrypoints::changed_in_transaction(cassie, session, source) {
        cassie.runtime.record_rollup_fallback("session-changes");
        return Ok(None);
    }
    let Some(rollup) = matching_rollup(cassie, source, plan) else {
        cassie.runtime.record_rollup_fallback("no-match");
        return Ok(None);
    };
    if cassie
        .midge
        .has_rollup_maintenance_debt(source)
        .map_err(QueryError::from)?
    {
        cassie.runtime.record_rollup_fallback("maintenance_pending");
        return Ok(None);
    }
    let source_generation = cassie
        .midge
        .collection_generation(source)
        .map_err(QueryError::from)?;
    if !rollup.is_fresh(source_generation) {
        cassie.runtime.record_rollup_fallback("stale");
        return Ok(None);
    }
    if !cassie.midge.statement_rollup_matches(&rollup)? {
        cassie.runtime.record_rollup_fallback("snapshot-definition");
        return Ok(None);
    }

    let Some(schema) = cassie.midge.collection_schema(source) else {
        return Ok(None);
    };
    if !stores_current_types(&rollup, &schema, user_functions) {
        cassie.runtime.record_rollup_fallback("aggregate-type");
        return Ok(None);
    }

    let mut batches = scan::scan(cassie, None, &rollup.output_collection, controls)?;
    show_bigint_sums(&rollup, &schema, user_functions, &mut batches);
    if !plan.order.is_empty() {
        let order = output_order::rollup_output_order(&rollup, plan);
        let eval = sort::EvalInput {
            order: &order,
            projection: &[],
            params,
            user_functions,
            search_context: None,
            session,
        };
        batches = sort::sort_batches_with_controls(batches, &eval, controls)?;
    }
    let projection = output_order::rollup_output_projection(&rollup, plan);
    let evaluation = filter::evaluation::ProjectionValueContext {
        params,
        search: None,
        functions: user_functions,
        session,
        resolver: None,
    };
    let (projected, _projected_output_memory) =
        project_charged(batches, &projection, &evaluation, controls)?;
    batches = projected;
    let rows = batch::flatten_batches(batches);
    let rows = super::source::slice_rows(rows, plan.offset_value(), plan.limit_value());
    cassie.runtime.record_rollup_rewrite(rollup.name);
    check_timeout(controls)?;
    Ok(Some(rows))
}

/// Whether the rollup stores each aggregate as the type that it has now. An
/// earlier version stored those of a domain as floats, which lose digits.
fn stores_current_types(
    rollup: &RollupMeta,
    schema: &Schema,
    user_functions: &HashMap<String, FunctionMeta>,
) -> bool {
    rollup.aggregates.iter().all(|aggregate| {
        matching::stored_aggregate(aggregate).is_some_and(|function| {
            aggregate_data_type(schema, &function, user_functions) == aggregate.data_type
        })
    })
}

/// A `SUM` of BIGINT is NUMERIC, and the rollup stores it as one. The aggregate
/// itself answers with an integer while the sum fits one.
fn show_bigint_sums(
    rollup: &RollupMeta,
    schema: &Schema,
    user_functions: &HashMap<String, FunctionMeta>,
    batches: &mut [Batch],
) {
    let sums = rollup.aggregates.iter().filter(|aggregate| {
        aggregate.function == "sum"
            && matching::stored_aggregate(aggregate).is_some_and(|function| {
                let argument = function.args.first();
                argument.is_some_and(|argument| {
                    crate::sql::binder::infer_expr_type(argument, schema, user_functions, &[])
                        .is_some_and(|data_type| *data_type.flattened() == DataType::BigInt)
                })
            })
    });
    let sums = sums.map(|sum| sum.alias.as_str()).collect::<Vec<_>>();
    if sums.is_empty() {
        return;
    }
    for (name, value) in batches.iter_mut().flatten().flat_map(BatchRow::entries_mut) {
        if let Value::Typed(sum) = value {
            if sums.contains(&&**name) {
                if let Ok(sum) = sum.text().parse() {
                    *value = Value::Int64(sum);
                }
            }
        }
    }
}

pub(super) fn mark_source_rollups_stale(cassie: &Cassie, source: &str) -> Result<(), QueryError> {
    for rollup in cassie.catalog.list_rollups_for_source(source) {
        cassie.midge.with_collection_gates(
            std::slice::from_ref(&rollup.output_collection),
            || -> Result<(), QueryError> {
                let Some(mut current_rollup) = cassie.catalog.get_rollup(&rollup.name) else {
                    return Ok(());
                };
                current_rollup.state = RollupState::Stale;
                current_rollup.refresh_cursor.lag_rows =
                    current_rollup.refresh_cursor.lag_rows.saturating_add(1);
                cassie
                    .midge
                    .put_rollup(&current_rollup)
                    .map_err(|error| QueryError::General(error.to_string()))?;
                cassie
                    .metadata_write_catalog
                    .register_rollup(current_rollup);
                Ok(())
            },
        )?;
    }
    Ok(())
}

pub(super) fn rewrite_name_for_plan(cassie: &Cassie, plan: &LogicalPlan) -> Option<String> {
    if !eligible_plan_shape(plan) {
        return None;
    }
    let QuerySource::Collection(source) = &plan.source else {
        return None;
    };
    if cassie
        .midge
        .has_rollup_maintenance_debt(source)
        .ok()
        .is_none_or(|pending| pending)
    {
        return None;
    }
    let source_generation = cassie.midge.collection_generation(source).ok()?;
    matching_rollup(cassie, source, plan)
        .filter(|rollup| rollup.is_fresh(source_generation))
        .map(|rollup| rollup.name)
}

pub(super) fn sync_rollup_debt_catalog(cassie: &Cassie, source: &str) -> Result<(), QueryError> {
    let Some(debt) = cassie
        .midge
        .maintenance_debt_for(source, "rollup")
        .map_err(QueryError::from)?
    else {
        cassie.catalog.unregister_maintenance_debt(source, "rollup");
        return Ok(());
    };
    cassie
        .catalog
        .register_maintenance_debt(MaintenanceDebtMeta::new(
            debt.collection,
            debt.artifact,
            debt.target_generation,
            debt.retry_count,
            debt.last_error,
        ));
    Ok(())
}

fn metadata_from_statement(
    cassie: &Cassie,
    statement: &crate::sql::ast::CreateRollupStatement,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Result<RollupMeta, QueryError> {
    let Expr::StringLiteral(width) = &statement.bucket.args[0] else {
        return Err(QueryError::General(
            "rollup time_bucket width must be a string literal".to_string(),
        ));
    };
    let Expr::Column(timestamp_field) = &statement.bucket.args[1] else {
        return Err(QueryError::General(
            "rollup time_bucket timestamp must be a column".to_string(),
        ));
    };
    let origin = statement
        .bucket
        .args
        .get(2)
        .map(legacy_rollup_expression_key);
    let schema = cassie
        .midge
        .collection_schema(&statement.source)
        .ok_or_else(|| QueryError::General("missing rollup source schema".into()))?;
    let aggregates = statement
        .aggregates
        .iter()
        .map(|item| aggregate_meta(&schema, item, user_functions))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RollupMeta::new(RollupDefinition {
        name: statement.name.clone(),
        source_collection: statement.source.clone(),
        timestamp_field: timestamp_field.clone(),
        bucket_width: width.clone(),
        origin,
        bucket_expr: legacy_rollup_expression_key(&Expr::Function(Box::new(
            statement.bucket.clone(),
        ))),
        group_keys: statement
            .group_by
            .iter()
            .map(legacy_rollup_expression_key)
            .collect(),
        aggregates,
        filter_expr: statement.filter.as_ref().map(encode_filter).transpose()?,
    }))
}

fn aggregate_meta(
    source_schema: &Schema,
    item: &SelectItem,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Result<RollupAggregateMeta, QueryError> {
    let SelectItem::Function { function, alias } = item else {
        return Err(QueryError::General(
            "rollup aggregate metadata requires a function".to_string(),
        ));
    };
    let alias = alias
        .clone()
        .unwrap_or_else(|| legacy_rollup_aggregate_alias(function));
    let expression =
        rollup_expression::canonical_aggregate_expression(function).map_err(QueryError::General)?;
    Ok(RollupAggregateMeta {
        alias,
        function: function.name.to_ascii_lowercase(),
        expression,
        data_type: aggregate_data_type(source_schema, function, user_functions),
    })
}

fn aggregate_data_type(
    source_schema: &Schema,
    function: &FunctionCall,
    user_functions: &HashMap<String, FunctionMeta>,
) -> DataType {
    crate::sql::binder::infer_expr_type(
        &Expr::Function(Box::new(function.clone())),
        source_schema,
        user_functions,
        &[],
    )
    .unwrap_or_else(|| {
        let argument_type = function.args.first().and_then(|expression| {
            crate::sql::binder::infer_expr_type(expression, source_schema, user_functions, &[])
        });
        aggregate_type::aggregate_result_type(&function.name, argument_type)
    })
}

fn create_rollup_collection(cassie: &Cassie, meta: &RollupMeta) -> Result<(), QueryError> {
    let schema = rollup_schema(cassie, meta);
    let is_retyped = cassie
        .midge
        .collection_schema(&meta.output_collection)
        .is_none_or(|stored| {
            let columns = |schema: &Schema| {
                let fields = schema.fields.iter();
                fields
                    .map(|field| (field.name.clone(), field.data_type.clone()))
                    .collect::<Vec<_>>()
            };
            columns(&stored) != columns(&schema)
        });
    let _ = cassie.midge.drop_collection(&meta.output_collection);
    let _ = cassie
        .catalog
        .unregister_collection(&meta.output_collection);
    cassie
        .midge
        .create_collection(&meta.output_collection, schema.clone())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_collection(
        &meta.output_collection,
        schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect(),
    );
    if is_retyped {
        // A refresh after a write is no statement that would do this itself.
        cassie.invalidate_plan_cache();
    }
    Ok(())
}

fn rollup_schema(cassie: &Cassie, meta: &RollupMeta) -> Schema {
    let mut fields = vec![FieldSchema {
        name: meta.bucket_expr.clone(),
        data_type: DataType::Text,
        nullable: true,
    }];
    for key in &meta.group_keys {
        fields.push(FieldSchema {
            name: key.clone(),
            data_type: cassie
                .catalog
                .field_type(&meta.source_collection, key)
                .unwrap_or(DataType::Text),
            nullable: true,
        });
    }
    fields.extend(meta.aggregates.iter().map(|aggregate| FieldSchema {
        name: aggregate.alias.clone(),
        data_type: aggregate.data_type.clone(),
        nullable: true,
    }));
    Schema { fields }
}

fn build_rollup_rows(
    cassie: &Cassie,
    meta: &RollupMeta,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    let plan = build_rollup_refresh_plan(meta)?;
    build_rollup_rows_for_plan(cassie, &plan, user_functions, controls)
}

fn build_rollup_rows_for_plan(
    cassie: &Cassie,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    let (batches, search_context) =
        read_rollup_source_batches(cassie, plan, user_functions, controls)?;
    let batches = materialize_rollup_batches(
        cassie,
        batches,
        plan,
        search_context.as_ref(),
        user_functions,
        controls,
    )?;
    Ok(batch::flatten_batches(batches))
}

fn build_rollup_refresh_plan(meta: &RollupMeta) -> Result<LogicalPlan, QueryError> {
    ensure_current_rollup_format(meta)?;
    Ok(LogicalPlan {
        command: None,
        source: QuerySource::Collection(
            crate::sql::IdentifierPath::parse(&meta.source_collection)
                .map_err(QueryError::General)?,
        ),
        collection: meta.source_collection.clone(),
        ctes: Vec::new(),
        distinct: false,
        distinct_on: Vec::new(),
        projection: rollup_projection(meta)?,
        filter: rollup_filter(meta)?,
        group_by: rollup_group_by(meta)?,
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    })
}

fn rollup_projection(meta: &RollupMeta) -> Result<Vec<SelectItem>, QueryError> {
    let mut projection = Vec::new();
    projection.push(SelectItem::Expr {
        expr: crate::sql::parser::parse_expression(&meta.bucket_expr)
            .map_err(|error| QueryError::General(error.to_string()))?,
        alias: Some(meta.bucket_expr.clone()),
    });
    projection.extend(meta.group_keys.iter().map(|name| SelectItem::Column {
        name: name.clone(),
        alias: None,
    }));
    for aggregate in &meta.aggregates {
        let Expr::Function(function) = crate::sql::parser::parse_expression(&aggregate.expression)
            .map_err(|error| QueryError::General(error.to_string()))?
        else {
            return Err(QueryError::General("invalid rollup aggregate".to_string()));
        };
        projection.push(SelectItem::Function {
            function: *function,
            alias: Some(aggregate.alias.clone()),
        });
    }
    Ok(projection)
}

fn rollup_group_by(meta: &RollupMeta) -> Result<Vec<Expr>, QueryError> {
    Ok(std::iter::once(
        crate::sql::parser::parse_expression(&meta.bucket_expr)
            .map_err(|error| QueryError::General(error.to_string()))?,
    )
    .chain(meta.group_keys.iter().map(|key| Expr::Column(key.clone())))
    .collect::<Vec<_>>())
}

fn rollup_filter(meta: &RollupMeta) -> Result<Option<Expr>, QueryError> {
    meta.filter_expr.as_deref().map(decode_filter).transpose()
}

/// The stored form of a rollup filter: canonical, fully parenthesized SQL that
/// parses back to the same tree. (`expr_key` is only a matching key, not SQL.)
pub(super) fn encode_filter(filter: &Expr) -> Result<String, QueryError> {
    rollup_expression::canonical_filter_expression(filter).map_err(QueryError::General)
}

fn decode_filter(stored: &str) -> Result<Expr, QueryError> {
    crate::sql::parser::parse_expression(stored).map_err(|error| {
        QueryError::General(format!(
            "rollup filter definition '{stored}' is unreadable ({error}); drop and recreate the rollup"
        ))
    })
}

fn read_rollup_source_batches(
    cassie: &Cassie,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Batch>, Option<filter::SearchContext>), QueryError> {
    let env = super::source::SourceExecutionEnv {
        cassie,
        session: None,
        binding_context: None,
        user_functions,
        params: &[],
        parameter_type_oids: &[],
        controls,
        columns: None,
    };
    let (batches, text_fields) = super::source::execute_query_source(
        &env,
        &plan.source,
        &mut super::CteContext::new(),
        false,
        None,
        None,
    )?;
    let search_context = if text_fields.is_empty() {
        None
    } else {
        Some(filter::SearchContext::from_rows(
            batches.iter().flat_map(|batch| batch.iter()),
            &text_fields,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        ))
    };
    if let Some(filter_expr) = &plan.filter {
        let filtered = filter::filter_batches(
            batches,
            filter_expr,
            &[],
            search_context.as_ref(),
            user_functions,
            None,
            controls,
        )?;
        return Ok((filtered, search_context));
    }
    Ok((batches, search_context))
}

fn materialize_rollup_batches(
    cassie: &Cassie,
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let batches = aggregate_exec::aggregate_query_batches(
        cassie,
        batches,
        &aggregate_exec::AggregateExecutionContext {
            plan,
            params: &[],
            parameter_type_oids: &[],
            search_context,
            user_functions,
            session: None,
            controls,
            #[cfg(test)]
            after_partition_row: None,
        },
    )?;
    project_rollup_batches(batches, plan, search_context, user_functions, controls)
        .map(|(batches, _memory)| batches)
}

fn project_rollup_batches(
    batches: Vec<Batch>,
    plan: &LogicalPlan,
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Batch>, QueryMemoryReservation), QueryError> {
    project_charged(
        batches,
        &plan.projection,
        &filter::evaluation::ProjectionValueContext {
            params: &[],
            search: search_context,
            functions: user_functions,
            session: None,
            resolver: None,
        },
        controls,
    )
}

/// Projects rows together with the memory their results hold.
fn project_charged(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    evaluation: &filter::evaluation::ProjectionValueContext<'_>,
    controls: &QueryExecutionControls,
) -> Result<(Vec<Batch>, QueryMemoryReservation), QueryError> {
    let session = evaluation.session;
    let mut memory = ProjectionOutputMemory::admit(controls, session, &batches, projection)?;
    let projected = memory.project(controls, batches, |batches, charge| {
        projection::project_batches_charging(batches, projection, evaluation, charge)
    })?;
    Ok((projected, memory.into_reservation()))
}

fn stable_rollup_row_id(
    meta: &RollupMeta,
    payload: &serde_json::Value,
) -> Result<String, QueryError> {
    row_identity::stable_row_id(meta, payload).map_err(QueryError::General)
}

fn value_to_json(value: Value) -> Result<serde_json::Value, QueryError> {
    match value {
        Value::Null => Ok(serde_json::Value::Null),
        Value::Bool(value) => Ok(serde_json::Value::Bool(value)),
        Value::Int64(value) => Ok(serde_json::Value::Number(value.into())),
        Value::Float64(value) => serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| {
                QueryError::General(
                    "non-finite FLOAT values cannot be stored in rollup outputs".to_string(),
                )
            }),
        Value::String(value) => Ok(serde_json::Value::String(value)),
        Value::Vector(value) => Ok(serde_json::json!(value.values)),
        Value::Json(value) => Ok(value),
        Value::Array(value) => Ok(value.to_storage_json()),
        Value::Typed(value) => Ok(value.to_json()),
    }
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| duration.as_millis().try_into().ok())
}
