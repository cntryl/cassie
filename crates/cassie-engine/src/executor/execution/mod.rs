pub(crate) mod owned_rows;

#[cfg(test)]
pub(crate) mod graph_memory_test_observer;

#[cfg(test)]
#[path = "owned_rows_result_tests.rs"]
mod owned_rows_result_tests;

#[cfg(test)]
#[path = "owned_rows_foundation_tests.rs"]
mod owned_rows_foundation_tests;

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use crate::app::{Cassie, CassieSession};
use crate::catalog;
use crate::catalog::virtual_views;
use crate::catalog::{FunctionMeta, ProcedureMeta, Volatility};
use crate::embeddings::{DistanceMetric, VectorIndexMetadata, VectorIndexRecord};
use crate::executor::batch::{self, Batch, BatchRow};
use crate::executor::{aggregate, filter, projection, scan, sort};
use crate::planner::logical::{LogicalCommand, LogicalPlan};
use crate::planner::physical::PhysicalPlan;
use crate::runtime::query_cache;
use crate::runtime::{FulltextIndexOptions, FulltextIndexOptionsCacheKey};
use crate::search::analyzer::AnalyzerConfig;
use crate::sql::ast::{
    BinaryOp, CommonTableExpression, CteQuery, Expr, FunctionCall, InsertSource, JoinKind,
    QuerySource, QueryStatement, SelectItem, SortDirection,
};
use crate::types::{DataType, FieldSchema, Schema, Value};
use cassie_catalog::{CollectionSchema, FieldMeta};

fn primary_key_indexes(
    table: &str,
    constraints: &[catalog::FieldConstraint],
) -> Vec<catalog::IndexMeta> {
    constraints
        .iter()
        .filter(|constraint| {
            constraint.primary_key
                && !catalog::is_composite_primary_key_member(constraint, constraints)
        })
        .map(|constraint| catalog::IndexMeta {
            definition_semantics_version: 0,
            collection: table.to_string(),
            name: catalog::canonical_identifier_component(
                &constraint
                    .primary_key_name
                    .clone()
                    .unwrap_or_else(|| format!("{}_pkey", catalog::local_name(table))),
            ),
            field: constraint.field.clone(),
            fields: vec![constraint.field.clone()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: catalog::IndexKind::Scalar,
            unique: true,
            options: BTreeMap::new(),
        })
        .collect()
}

mod command_output;
mod comment_command;
mod types;
pub(in crate::executor) use types::ExecutionBreakdownDurations;
pub use types::{ExecutionBreakdownMicros, ExecutionBreakdownOutput, QueryError};

mod constant_planning;
mod table_reads;
mod volatile_plan_inspection;
pub(crate) use constant_planning::check_plan as check_plan_constants;
pub(crate) use constant_planning::check_plan_with_parameters as check_bound_plan_constants;
pub(crate) use table_reads::plan_table_reads;
pub(crate) use volatile_plan_inspection::{
    cte_evaluates_volatile, depends_on_statement, PlanCalls,
};
mod cte;
mod dispatch;
mod entrypoints;
mod exists_correlated;
mod exists_phase;
mod exists_plan;
mod exists_projection;
mod exists_target;
mod modifying_ctes;
mod outer_names;
mod subquery_bounds;
mod subquery_columns;
mod subquery_eval;
mod subquery_runs;
mod subquery_values;
pub(crate) use subquery_eval::MULTIPLE_ROWS as SUBQUERY_MULTIPLE_ROWS;
mod result;

pub(crate) use entrypoints::{
    mark_source_projections_stale_external, mark_truncated_source_stale,
    refresh_rollups_for_source_external, refresh_rollups_for_source_with_report_external,
    rollup_rewrite_name_for_plan, run_with_session_controls,
    run_with_session_parameter_oids_for_operation, sync_derived_maintenance_debt_external,
};
pub use entrypoints::{run, run_with_controls, run_with_execution_breakdown};
pub(crate) use scored::explain_filtered_strategy;
pub(crate) use scored::install_ann_rerank_barriers;
pub(crate) use scored::vector_top_k_shape;

use cte::{execute_cte, CteContext};
#[cfg(test)]
use dispatch::execute_physical_plan;
use dispatch::{
    build_logical_plan, build_logical_plan_in_context, build_logical_plan_in_session,
    check_timeout, check_timeout_at, execute_physical_plan_with_parameter_oids, execute_plan,
    execute_plan_with_execution_breakdown, execute_plan_with_outer_row,
    execute_plan_with_parameter_oids, plan_execution_env_with_binding_context,
    plan_execution_env_with_parameter_oids, reserve_projection_output_before_building,
    resolve_exists_expr, resolve_exists_expr_with_local_args, resolve_statement_exists,
    settle_batches, ExistsResolutionContext, PlanExecutionEnv,
};
#[cfg(test)]
use dispatch::{preferred_access_path_route, AccessPathRoute};
use result::{build_select_result, compare_query_values, deduce_text_fields, row_signature};

pub(crate) mod dml;
pub(crate) use dml::{delete_is_joined, joined_returning_schema, update_is_joined};
pub(crate) use dml::{repeatable_conflict_failure, resolve_transaction_conflict_intents};
mod dml_command;
mod dml_referential_actions;
pub(crate) use dml_referential_actions::{index_finds_reference, IndexedReference};
#[path = "dml_upsert_wait.rs"]
mod dml_upsert_wait;

pub(crate) fn delete_document_with_referential_actions(
    cassie: &crate::app::Cassie,
    table: &str,
    row_id: &str,
    payload: &serde_json::Value,
    cancellation: cassie_runtime::controls::QueryCancellationHandle,
) -> Result<bool, cassie_runtime::CassieError> {
    dml_referential_actions::delete_document_with_referential_actions(
        cassie,
        table,
        row_id,
        payload,
        cancellation,
    )
}
mod generated_column_alter;
mod identity_alter;
mod maintained_output;
mod materialized_projection;
mod materialized_view_rename;
pub(crate) use materialized_projection::projection_verification_column_definitions;
mod materialized_view_concurrent;
pub(crate) use materialized_view_concurrent::refresh_materialized_view_concurrently_external;
mod materialized_projection_maintenance;
mod materialized_projection_versions;
mod projection_diff;
pub(crate) use projection_diff::{
    compare_projection_column_definitions, diff_projection_column_definitions,
};
mod projection_repair;
pub(crate) use projection_repair::repair_projection_column_definitions;
mod column_storage_command;
mod column_vector_plan;
pub(crate) use column_vector_plan::column_vector_eligibility;
mod composite_view_dependents;
mod composite_view_rewrite;
mod domain_check_definition;
mod domain_command;
mod domain_schema_scope;
mod domain_view_dependents;
mod enum_command;
mod enum_domains;
mod enum_schema_scope;
mod enum_views;
mod extension_command;
mod property_graph_command;
mod property_graph_dependents;
mod property_graph_views;
mod retention;
mod role_command;
mod rollups;
mod routine_drop;
pub(super) mod schema_command;
mod schema_creation;
pub(crate) mod schema_row_reads;
mod schema_sql_rewrite;
mod schema_type_rename;
mod sequence_command;
mod sequence_default_dependents;
mod session_command;
mod table_like_comments;
mod type_alter;
mod type_command;
mod type_publish;
mod view_dependents;
pub(crate) use session_command::show_result_columns;
mod vector_index_command;

mod source;
pub(crate) use index_read::named_rows::indexes_that_can_name_rows;
pub(crate) use source::{aggregate_signature, explain_graph_sources, expr_key, group_expr_name};
mod scored;
pub(crate) use scored::{vector_prefilter_fallback_reason, vector_prefilter_supported};

mod analytical_projection;
mod index_probe_canonicalization;
mod index_probe_constants;
mod index_read;
mod order_alias_shadow;
mod ordered_read;
pub(crate) use ordered_read::column_vector_top_k_candidate;
mod projected_read;
mod projection_handoff;
mod scalar_equality_probe;
mod scalar_index_constraints;
mod time_series_read;

mod fulltext_options;
pub(crate) use fulltext_options::load_fulltext_index_options;
mod statement_data_dependency;
pub(crate) use statement_data_dependency::plan_needs_statement_data;
mod plan_inspection;
pub(crate) use plan_inspection::{plan_needs_user_functions, plan_uses_function_including_views};
mod aggregate_accel;
mod aggregate_exec;
mod statement_snapshot;
mod stored_views;
mod window_exec;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use schema_creation::install_checkpoint_ddl_stage_hook;

#[cfg(test)]
mod statement_visibility;
#[cfg(test)]
pub(crate) use statement_visibility::JoinReadProbe;

#[cfg(test)]
mod exists_phase_tests;

#[cfg(test)]
mod cte_reachability_tests;
