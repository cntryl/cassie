use super::{
    observation_is_outlier, recompute_feedback_confidence, stable_fingerprint, CassieError,
    RuntimeFeedbackObservation, RuntimeFeedbackRecord, RuntimeFeedbackState,
};

#[must_use]
pub fn sql_fingerprint(statement: &crate::sql::ast::ParsedStatement) -> u64 {
    stable_fingerprint(&statement.statement)
}

#[must_use]
pub fn error_class(error: &CassieError) -> &'static str {
    match error {
        CassieError::CollectionNotFound(_) => "collection_not_found",
        CassieError::NotNullViolation { .. } => "not_null_violation",
        CassieError::UniqueViolation { .. } => "unique_violation",
        CassieError::Diagnostic(error) if error.sql_state == "23505" => "unique_violation",
        CassieError::CheckViolation { .. } => "check_violation",
        CassieError::ForeignKeyViolation { .. } => "foreign_key_violation",
        CassieError::ArrayInput(_) => "array_input",
        CassieError::NullArrayElement => "null_array_element",
        CassieError::CardinalityViolation(_) => "cardinality_violation",
        CassieError::Parse(_) => "parse",
        CassieError::InvalidQuery(_) => "invalid_query",
        CassieError::UndefinedColumn(_) => "undefined_column",
        CassieError::DeferredCorrelatedResolution { .. } => "deferred_correlated_resolution",
        CassieError::AmbiguousColumn(_) => "ambiguous_column",
        CassieError::Planner(_) => "planner",
        CassieError::Execution(_)
        | CassieError::FloatInput(_)
        | CassieError::BooleanInput(_)
        | CassieError::IntegerBytea(_)
        | CassieError::SizeInput(_)
        | CassieError::AmbiguousFunction(_)
        | CassieError::ByteaIndex { .. }
        | CassieError::ByteaInput(_)
        | CassieError::ObjectIdentifier(_)
        | CassieError::TypeInput(_)
        | CassieError::OwnedNumericLiteral(_)
        | CassieError::Sequence(_)
        | CassieError::Diagnostic(_)
        | CassieError::SessionObject(_) => "execution",
        CassieError::Transaction { .. } => "transaction",
        CassieError::DeadlineExceeded
        | CassieError::CopyWritePressureDeadlineExceeded
        | CassieError::ExplainReportDeadlineExceeded
        | CassieError::RestDeadlineExceeded => "deadline_exceeded",
        CassieError::QueryCanceled | CassieError::RestResponseCanceled => "query_canceled",
        CassieError::ResourceLimit(_) => "resource_limit",
        CassieError::Configuration(_) => "configuration",
        CassieError::InvalidVector(_) => "invalid_vector",
        CassieError::InvalidEmbedding(_) => "invalid_embedding",
        CassieError::InvalidParameterValue(_) => "invalid_parameter_value",
        CassieError::EmbeddingUnavailable(_) => "embedding_unavailable",
        CassieError::Unauthorized => "unauthorized",
        CassieError::AuthenticationRateLimited => "authentication_rate_limited",
        CassieError::InsufficientPrivilege => "insufficient_privilege",
        CassieError::CatalogObjectNotFound { .. } => "catalog_object_not_found",
        CassieError::CatalogObjectAlreadyExists { .. } => "catalog_object_already_exists",
        CassieError::AmbiguousRelation(_) => "ambiguous_relation",
        CassieError::NotFound(_) => "not_found",
        CassieError::Unsupported(_) => "unsupported",
        CassieError::Storage(_) => "storage",
        CassieError::StorageBootstrap(_) => "storage_bootstrap",
        CassieError::StorageMissingFamily(_) => "storage_missing_family",
        CassieError::StorageRetryable(_) => "storage_retryable",
    }
}

pub(super) fn apply_feedback_observation(
    record: &mut RuntimeFeedbackRecord,
    observation: &RuntimeFeedbackObservation,
    now_ms: u64,
) {
    record.executions = record.executions.saturating_add(1);
    record.rows_in_total = record.rows_in_total.saturating_add(observation.rows_in);
    record.rows_out_total = record.rows_out_total.saturating_add(observation.rows_out);
    record.elapsed_ms_total = record
        .elapsed_ms_total
        .saturating_add(observation.elapsed_ms);
    record.storage_reads_total = record
        .storage_reads_total
        .saturating_add(observation.storage_reads);
    record.storage_writes_total = record
        .storage_writes_total
        .saturating_add(observation.storage_writes);
    record.temp_writes_total = record
        .temp_writes_total
        .saturating_add(observation.temp_writes);
    record.candidate_count_total = record
        .candidate_count_total
        .saturating_add(observation.candidate_count);
    record.result_count_total = record
        .result_count_total
        .saturating_add(observation.result_count);
    if let Some(error_class) = observation.error_class.as_ref() {
        record.errors_total = record.errors_total.saturating_add(1);
        record.last_error_class = Some(error_class.clone());
    }
    if observation_is_outlier(record, observation) {
        record.outlier_samples = record.outlier_samples.saturating_add(1);
    } else {
        record.stable_samples = record.stable_samples.saturating_add(1);
        record.stable_rows_in_total = record
            .stable_rows_in_total
            .saturating_add(observation.rows_in);
        record.stable_rows_out_total = record
            .stable_rows_out_total
            .saturating_add(observation.rows_out);
        record.stable_elapsed_ms_total = record
            .stable_elapsed_ms_total
            .saturating_add(observation.elapsed_ms);
        record.stable_storage_reads_total = record
            .stable_storage_reads_total
            .saturating_add(observation.storage_reads);
        record.stable_storage_writes_total = record
            .stable_storage_writes_total
            .saturating_add(observation.storage_writes);
        record.stable_temp_writes_total = record
            .stable_temp_writes_total
            .saturating_add(observation.temp_writes);
        record.stable_candidate_count_total = record
            .stable_candidate_count_total
            .saturating_add(observation.candidate_count);
        record.stable_result_count_total = record
            .stable_result_count_total
            .saturating_add(observation.result_count);
        if observation.spilled {
            record.spill_samples = record.spill_samples.saturating_add(1);
        }
        if observation.memory_pressure {
            record.memory_pressure_samples = record.memory_pressure_samples.saturating_add(1);
        }
    }
    if record.first_seen_ms == 0 {
        record.first_seen_ms = now_ms;
    }
    record.last_seen_ms = now_ms;
    recompute_feedback_confidence(record);
}

pub(super) fn prune_feedback_by_age(
    feedback: &mut RuntimeFeedbackState,
    now_ms: u64,
    ttl_seconds: u64,
) -> u64 {
    if ttl_seconds == 0 {
        return 0;
    }

    let ttl_ms = ttl_seconds.saturating_mul(1_000);
    let expired = feedback
        .entries
        .iter()
        .filter(|(_, record)| now_ms.saturating_sub(record.last_seen_ms) > ttl_ms)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();

    for key in &expired {
        feedback.entries.remove(key);
        if let Some(position) = feedback.order.iter().position(|entry| entry == key) {
            feedback.order.remove(position);
        }
        if !feedback.pending_deletes.contains(key) {
            feedback.pending_deletes.push(key.clone());
        }
    }

    u64::try_from(expired.len()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use crate::planner::logical::LogicalPlan;
    use crate::planner::physical::PhysicalPlan;
    use crate::runtime::RuntimeState;
    use crate::sql::ast::QuerySource;
    use cassie_planner::physical::Operator;
    use cassie_runtime::cache::{ExecutionMode, ParameterShape, PlanCacheKey};
    use std::sync::Arc;

    fn sample_plan() -> PhysicalPlan {
        PhysicalPlan {
            collection: "bench_documents".to_string(),
            operators: vec![Operator::Scan, Operator::Filter, Operator::Project],
            estimates: cassie_planner::physical::PlanEstimates::default(),
            operator_feedback: cassie_planner::physical::OperatorFeedbackPlanDiagnostics::default(),
            adaptive_plan: cassie_planner::physical::AdaptivePlanDiagnostics::default(),
            read: cassie_planner::physical::PhysicalReadPlan {
                access_path: cassie_planner::physical::ReadAccessPath::CollectionScan,
                access_path_reason: "sample-plan".to_string(),
                ..cassie_planner::physical::PhysicalReadPlan::default()
            },
            top_k: cassie_planner::physical::PhysicalTopKPlan::default(),
            join: cassie_planner::physical::PhysicalJoinPlan::default(),
            aggregate: cassie_planner::physical::PhysicalAggregatePlan::default(),
            projection: cassie_planner::physical::PhysicalProjectionPlan {
                shape: cassie_planner::physical::ProjectionShape::Collection,
            },
            output_memo: cassie_planner::physical::PlanOutputMemo::default(),
            wire_output_memo: cassie_planner::physical::PlanOutputMemo::default(),
            collection_schema: None,
            logical: LogicalPlan {
                command: None,
                source: QuerySource::Collection(
                    crate::sql::IdentifierPath::parse("bench_documents")
                        .expect("benchmark relation path"),
                ),
                collection: "bench_documents".to_string(),
                ctes: Vec::new(),
                distinct: false,
                distinct_on: Vec::new(),
                projection: Vec::new(),
                filter: None,
                group_by: Vec::new(),
                grouping_subtotal: false,
                having: None,
                order: Vec::new(),
                limit: Some(crate::sql::ast::Expr::IntegerLiteral(20)),
                offset: None,
                set: None,
            },
        }
    }

    #[test]
    fn should_reuse_cached_plan_arc_on_lookup() {
        // Arrange
        let runtime = RuntimeState::new(crate::config::CassieRuntimeLimits::default()).unwrap();
        let key = PlanCacheKey {
            sql_fingerprint: 42,
            schema_epoch: 1,
            data_epoch: 2,
            index_feedback_epoch: 3,
            cost_model_version: 1,
            adaptive_config_hash: 0,
            parameter_shape: vec![ParameterShape::Int64],
            mode: ExecutionMode::SimpleQuery,
            database: Some("postgres".to_string()),
            search_path: vec!["public".to_string()],
        };
        runtime.plan_cache_store(key.clone(), Arc::new(sample_plan()), false);

        // Act
        let first = runtime.plan_cache_lookup(&key).expect("cached plan");
        let second = runtime.plan_cache_lookup(&key).expect("cached plan");

        // Assert
        assert!(Arc::ptr_eq(&first.plan, &second.plan));
    }
}
