//! Exhaustive owned-field accounting for retained catalog metadata.

use super::{HeapBytes, SnapshotControls};

impl<C: SnapshotControls> HeapBytes<C> for cassie_core::catalog::ObjectCommentMeta {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        cassie_core::request::accounted::retained::add(
            self.address.database.heap_bytes(controls)?,
            self.description.heap_bytes(controls)?,
        )
        .map_err(Into::into)
    }
}

impl<C: SnapshotControls> HeapBytes<C> for cassie_core::catalog::role::RoleGrantTarget {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        Ok(0)
    }
}

impl<C: SnapshotControls> super::ExactMetadataEq<C>
    for cassie_core::catalog::role::RoleGrantTarget
{
    fn exact_eq(&self, other: &Self, controls: &C) -> Result<bool, C::Error> {
        controls.check_interruption()?;
        Ok(self == other)
    }
}

unit_enum_heap!(cassie_core::catalog::declarations::RoleObjectPrivilege {
    Usage,
    Select,
    Insert,
    Update,
    Delete
});

metadata_heap!(cassie_core::catalog::role::RoleObjectGrantMeta {
    database_family,
    role_id,
    target,
    privileges,
});

metadata_heap!(
    cassie_core::catalog::storage_metadata::CollectionCardinalityStats {
        built_generation,
        row_count,
        row_count_carry,
        hydrated,
        indexes,
        fields,
    }
);

metadata_heap!(cassie_core::catalog::CollectionMeta {
    name,
    storage_id,
    row_type_object_id,
    row_array_object_id,
    row_type_revision,
    has_ever_had_indexes,
    description,
    storage_mode,
    storage_version,
});

metadata_heap!(crate::CollectionSchema { collection, fields });

metadata_heap!(cassie_core::types::Schema { fields });
metadata_heap!(cassie_core::types::FieldSchema {
    name,
    data_type,
    nullable
});

unit_enum_heap!(cassie_core::catalog::CollectionStorageMode {
    RowStore,
    ColumnIndexed,
    ColumnStore
});

metadata_heap!(C; cassie_sql::declarations::ConstraintCheck<C::ExpressionAttachment> {
    field,
    field_cast,
    value_cast,
    operator,
    value,
    bound_expression,
});

unit_enum_heap!(cassie_sql::declarations::ConstraintOperator {
    Expression,
    Eq,
    NotEq,
    Lt,
    Lte,
    Gt,
    Gte,
    Like,
    IsDistinctFrom,
    IsNotDistinctFrom
});

metadata_heap!(cassie_core::catalog::scope::DatabaseMeta {
    name,
    description,
    physical_family,
});

metadata_heap!(
    cassie_core::catalog::storage_metadata::FieldCardinalityStats {
        non_null_count,
        null_count,
        missing_count,
        distinct_count,
        min_value,
        max_value,
        sample_count,
        histogram_buckets,
        heavy_hitters,
        confidence,
        stale_reason,
    }
);

metadata_heap!(C; cassie_sql::declarations::FieldConstraint<C::ExpressionAttachment> {
    definition_semantics_version,
    field,
    primary_key_name,
    primary_key_oid,
    primary_key_ordinal,
    unique_name,
    unique_oid,
    unique_ordinal,
    constraint_index_name,
    constraint_index_include_fields,
    constraint_index_options,
    check_name,
    check_oid,
    foreign_key_name,
    foreign_key_oid,
    foreign_key_ordinal,
    foreign_key_on_delete,
    foreign_key_on_update,
    not_null,
    not_null_ownership,
    not_null_name,
    not_null_oid,
    unique,
    unique_null_policy,
    primary_key,
    default_value,
    default_expression,
    default_sequence,
    default_sequence_owned,
    check,
    references_table,
    references_field,
    foreign_key_terms,
    identity,
    identity_options,
    generated,
    storage,
    compression,
});

metadata_heap!(cassie_core::catalog::foreign_key::ForeignKeyColumn {
    field,
    references_field,
});

metadata_heap!(cassie_core::catalog::foreign_key::ForeignKeyTerms {
    further_columns,
    timing,
    not_valid,
});

metadata_heap!(cassie_core::catalog::storage_metadata::FieldHeavyHitter { value, count });

metadata_heap!(
    cassie_core::catalog::storage_metadata::FieldHistogramBucket {
        lower,
        upper,
        count,
    }
);

metadata_heap!(crate::FieldMeta {
    name,
    data_type,
    domain,
    is_indexed,
    boost,
});

metadata_heap!(cassie_sql::routine_declarations::FunctionArgMeta { name, data_type });

metadata_heap!(cassie_sql::routine_declarations::FunctionMeta {
    definition_semantics_version,
    name,
    args,
    return_type,
    volatility,
    body,
    object_id,
});

metadata_heap!(cassie_sql::routine_declarations::ExtensionMeta {
    format_version,
    database,
    name,
    version,
    schema,
    owner_oid,
    object_id,
    digest_text_object_id,
    digest_bytea_object_id,
    vector_type_object_id,
    vector_catalog_identities,
});

metadata_heap!(cassie_core::types::composite::CompositeField { name, data_type });

metadata_heap!(cassie_core::catalog::composite_type::CompositeTypeMeta {
    format_version,
    database,
    name,
    object_id,
    array_object_id,
    relation_object_id,
    owner_oid,
    revision,
    fields,
    dropped_positions,
});

metadata_heap!(cassie_sql::routine_declarations::VectorCatalogIdentitySet {
    operators,
    hnsw,
    ivfflat,
});

metadata_heap!(
    cassie_sql::routine_declarations::VectorDistanceOperatorIds {
        l2,
        inner_product,
        cosine,
    }
);

metadata_heap!(
    cassie_sql::routine_declarations::VectorAnnCatalogIdentityIds {
        access_method,
        l2_operator_family,
        inner_product_operator_family,
        cosine_operator_family,
        l2_operator_class,
        inner_product_operator_class,
        cosine_operator_class,
    }
);

metadata_heap!(cassie_core::catalog::property_graph::PropertyGraphMeta {
    name,
    object_id,
    graph_id,
    database_id,
    vertices,
    edges,
});

metadata_heap!(cassie_core::catalog::property_graph::GraphVertexMeta {
    mapping_id,
    alias,
    table,
    key,
    labels,
});

metadata_heap!(cassie_core::catalog::property_graph::GraphEdgeMeta {
    mapping_id,
    alias,
    table,
    key,
    source,
    destination,
    labels,
});

metadata_heap!(cassie_core::catalog::property_graph::GraphKeyColumn { name, data_type });

metadata_heap!(cassie_core::catalog::property_graph::GraphEndpointMeta {
    columns,
    vertex_alias,
});

metadata_heap!(cassie_core::catalog::property_graph::GraphLabelMeta { name, properties });

metadata_heap!(cassie_core::catalog::property_graph::GraphPropertyMeta {
    name,
    column,
    data_type,
});

unit_enum_heap!(cassie_core::catalog::declarations::IdentityGeneration { Always, ByDefault });

metadata_heap!(cassie_core::catalog::storage_metadata::IndexCardinalityStats { cardinality });

unit_enum_heap!(cassie_core::catalog::declarations::IndexKind {
    Scalar,
    FullText,
    Vector,
    Hybrid,
    Column,
    TimeSeries
});

metadata_heap!(cassie_sql::catalog_declarations::IndexMeta {
    definition_semantics_version,
    collection,
    name,
    field,
    fields,
    expressions,
    include_fields,
    predicate,
    kind,
    unique,
    options,
});

metadata_heap!(cassie_sql::maintenance_declarations::MaintenanceDebtMeta {
    collection,
    artifact,
    target_generation,
    retry_count,
    last_error,
    fallback_reason,
});

metadata_heap!(
    cassie_sql::catalog_declarations::MaterializedProjectionMeta {
        definition_semantics_version,
        name,
        query,
        definition_search_path,
        options,
        output_collection,
        source_collections,
        schema_epoch,
        output_schema,
        state,
        definition_fingerprint,
        refresh_cursor,
        last_built_ms,
    }
);

unit_enum_heap!(cassie_core::catalog::MaterializedProjectionState {
    Building,
    Ready,
    Stale,
    Failed
});

metadata_heap!(cassie_core::catalog::NamespaceMeta {
    name,
    description,
    object_id,
    system_owner,
});

unit_enum_heap!(cassie_sql::declarations::NotNullOwnership {
    None,
    Explicit,
    PrimaryKey,
    ExplicitAndPrimaryKey
});

metadata_heap!(
    cassie_core::catalog::operational::OperationalAssignmentMeta {
        assignment_id,
        node_id,
        projection_id,
        tenant,
        partition_key,
        generation,
        state,
        routing_hint,
        updated_ms,
    }
);

unit_enum_heap!(
    cassie_core::catalog::operational::OperationalAssignmentState {
        Claimed,
        Draining,
        Released,
        Failed
    }
);

metadata_heap!(cassie_sql::routine_declarations::ProcedureMeta {
    definition_semantics_version,
    name,
    args,
    body,
    object_id,
});

metadata_heap!(cassie_core::catalog::ProjectionComparisonReportMeta {
    report_id,
    created_ms,
    target,
    target_version_id,
    state,
    compatibility_status,
    root_digest,
    manifest_digest,
    mismatch_count,
    unverifiable_count,
    diagnostic_sample,
    last_error,
});

metadata_heap!(
    cassie_core::catalog::projection_reports::ProjectionConsistencyReportMeta {
        report_id,
        created_ms,
        projection_id,
        projection_version_id,
        state,
        compatibility_status,
        manifest_count,
        instance_ids,
        root_digest,
        manifest_digest,
        mismatch_count,
        divergent_range_count,
        divergent_row_count,
        stale_manifest_count,
        incompatible_manifest_count,
        unverifiable_count,
        diagnostic_sample,
        last_error,
    }
);

unit_enum_heap!(cassie_core::catalog::ProjectionFreshness {
    Unknown,
    Fresh,
    Stale,
    Rebuilding,
    Failed
});

metadata_heap!(cassie_core::catalog::ProjectionHashAlgorithmMeta {
    algorithm,
    digest_length,
    canonical_encoder_version,
    hash_version,
});

metadata_heap!(cassie_core::catalog::ProjectionHashCoverageMeta {
    state,
    row_count,
    range_count,
    source_checkpoint,
    projection_version_id,
    last_computed_ms,
    digest,
    last_error,
});

metadata_heap!(cassie_core::catalog::ProjectionHashMeta {
    algorithm,
    rows,
    ranges,
    root,
});

metadata_heap!(cassie_core::catalog::ProjectionIntegrityReportMeta {
    state,
    target,
    version_id,
    mode,
    checked_components,
    skipped_components,
    mismatch_count,
    missing_count,
    stale_count,
    repairable,
    elapsed_ms,
    completed_ms,
    last_error,
});

unit_enum_heap!(cassie_core::catalog::ProjectionKind {
    Collection,
    Materialized
});

metadata_heap!(cassie_sql::catalog_declarations::ProjectionMeta {
    projection_id,
    collection,
    kind,
    schema_version,
    offset,
    lag,
    rebuild_state,
    source_identity,
    source_generations,
    source_checkpoint,
    source_position,
    last_applied_event_id,
    replay_batch_id,
    applied_event_count,
    skipped_duplicate_count,
    freshness,
    last_error,
    materialized,
    versions,
    active_version,
    swap,
    hashes,
    verification,
    integrity,
    version_high_water,
});

unit_enum_heap!(cassie_core::catalog::ProjectionRebuildState {
    Idle,
    Rebuilding,
    Failed
});

metadata_heap!(cassie_core::catalog::ProjectionRebuildVerificationMeta {
    state,
    started_ms,
    completed_ms,
    mismatch_count,
    unverifiable_ranges,
    failure_reason,
});

metadata_heap!(
    cassie_core::catalog::projection_reports::ProjectionRepairReportMeta {
        report_id,
        created_ms,
        projection_name,
        target,
        version_id,
        scope,
        action,
        state,
        executable,
        affected_objects,
        source_report_state,
        source_mismatch_count,
        source_missing_count,
        source_stale_count,
        verification_required,
        post_verification_state,
        last_error,
    }
);

metadata_heap!(cassie_core::catalog::ProjectionSwapMeta {
    target_version_id,
    previous_version_id,
    swapped_at_ms,
    unsafe_override,
    last_error,
});

unit_enum_heap!(cassie_core::catalog::ProjectionVerificationState {
    Unknown,
    Current,
    Stale,
    Missing,
    Incomplete,
    Incompatible,
    Empty,
    Pending,
    Running,
    Verified,
    Failed,
    Unverifiable,
    Skipped
});

metadata_heap!(
    cassie_core::catalog::projection::ProjectionSourceGeneration {
        relation_id,
        generation,
    }
);

metadata_heap!(cassie_core::catalog::ProjectionVersionMeta {
    version_id,
    output_collection,
    definition_fingerprint,
    source_schema_epoch,
    state,
    created_ms,
    activated_ms,
    retired_ms,
    last_error,
    verification,
    source_generations,
});

unit_enum_heap!(cassie_core::catalog::ProjectionVersionState {
    Building,
    Built,
    Active,
    Failed,
    Retired
});

unit_enum_heap!(cassie_core::catalog::retention::RetentionEnforcementMode { Explicit });

metadata_heap!(cassie_core::catalog::retention::RetentionPolicyMeta {
    name,
    collection,
    timestamp_field,
    retention_duration,
    enforcement_mode,
    state,
    last_enforced_ms,
    last_deleted_rows,
    last_skipped_rows,
    last_error,
    schedule_state,
    next_due_at_us,
    pending_cutoff_us,
    pending_retention_duration,
    pending_last_row_id,
    pending_scanned_rows,
    pending_deleted_rows,
    pending_skipped_rows,
    last_successful_cutoff_us,
    last_failure,
});

unit_enum_heap!(cassie_core::catalog::retention::RetentionPolicyState { Ready, Error });
unit_enum_heap!(cassie_core::catalog::retention::RetentionScheduleState {
    Unscheduled,
    Active,
    Suspended
});

metadata_heap!(cassie_core::catalog::role::RoleMeta {
    name,
    can_login,
    aws_iam_login,
    is_admin,
    password_hash,
    database_grants,
    explicit_database_grants,
    object_id,
});

metadata_heap!(cassie_sql::rollup_declarations::RollupAggregateMeta {
    alias,
    function,
    expression,
    data_type,
});

metadata_heap!(cassie_sql::rollup_declarations::RollupMeta {
    definition_semantics_version,
    name,
    source_collection,
    output_collection,
    timestamp_field,
    bucket_width,
    origin,
    bucket_expr,
    group_keys,
    aggregates,
    filter_expr,
    version,
    output_key_format,
    state,
    refresh_cursor,
});

metadata_heap!(cassie_sql::rollup_declarations::RollupRefreshCursor {
    source_generation,
    source_epoch,
    last_refresh_ms,
    source_row_count,
    lag_rows,
});

unit_enum_heap!(cassie_sql::rollup_declarations::RollupState {
    Building,
    Ready,
    Stale
});

metadata_heap!(cassie_core::catalog::sequence::SequenceMeta {
    name,
    data_type,
    start_value,
    increment_by,
    current_value,
    is_called,
    min_value,
    max_value,
    cache,
    cycle,
    owned_by,
    persistence,
    object_id,
});

metadata_heap!(cassie_core::catalog::declarations::SequenceOptions {
    data_type,
    increment,
    min_value,
    max_value,
    start,
    restart,
    cache,
    cycle,
});

metadata_heap!(cassie_core::catalog::sequence::SequenceOwner { table, column });

unit_enum_heap!(cassie_core::catalog::declarations::SequencePersistence {
    Permanent,
    Unlogged,
    Temporary
});

unit_enum_heap!(cassie_core::catalog::declarations::UniqueNullPolicy {
    Distinct,
    NotDistinct
});

metadata_heap!(cassie_sql::routine_declarations::ViewMeta {
    definition_semantics_version,
    name,
    query,
    schema,
    object_id,
    extension_dependency_ids,
    function_dependency_ids,
    function_dependency_database,
    function_dependency_search_path,
    definition_relations,
});

unit_enum_heap!(cassie_sql::routine_declarations::Volatility {
    Immutable,
    Stable,
    Volatile
});

// A domain descriptor is shared behind an `Arc`; a clone retains no copy.
impl<C: SnapshotControls> HeapBytes<C> for cassie_core::types::DomainRef {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        Ok(0)
    }
}

impl<C: SnapshotControls> super::ExactMetadataEq<C> for cassie_core::types::DomainRef {
    fn exact_eq(&self, other: &Self, controls: &C) -> Result<bool, C::Error> {
        controls.check_interruption()?;
        Ok(self == other)
    }
}

metadata_heap!(cassie_core::types::DomainDefault {
    sql,
    value,
    expression,
});

metadata_heap!(cassie_core::types::DomainCheck {
    name,
    sql,
    validated,
});

metadata_heap!(cassie_core::catalog::domain_type::DomainTypeMeta {
    format_version,
    database,
    name,
    object_id,
    array_object_id,
    owner_oid,
    revision,
    base,
    not_null,
    default,
    checks,
});

metadata_heap!(cassie_core::types::EnumMember {
    member_id,
    label,
    sort_order,
    uncommitted,
});

metadata_heap!(cassie_core::catalog::enum_type::EnumTypeMeta {
    format_version,
    database,
    name,
    object_id,
    array_object_id,
    owner_oid,
    revision,
    members,
});

unit_enum_heap!(cassie_core::catalog::foreign_key::ForeignKeyTiming {
    NotDeferrable,
    Deferrable,
    InitiallyDeferred
});

unit_enum_heap!(cassie_core::catalog::column_storage::ColumnStorage {
    Plain,
    External,
    Extended,
    Main,
});

unit_enum_heap!(cassie_core::catalog::column_storage::ColumnCompression { Pglz, Lz4 });
