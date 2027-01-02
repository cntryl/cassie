//! Standalone cache inputs shared by the request benchmarks. Each non-null
//! parameter for SELECT 42 WHERE $1 IS NOT NULL admits the same payload.
use cassie_core::types::Value;
use cassie_runtime::{
    cache::{hash_params, CacheSettings, ExecutionMode, ExecutionResultCacheKey, ResultVersion},
    controls::QueryExecutionControls,
    ColumnMeta, QueryResult,
};

pub(super) fn key(id: i64) -> ExecutionResultCacheKey {
    ExecutionResultCacheKey {
        sql_fingerprint: 42,
        params_hash: hash_params(&[Value::Int64(id)]),
        schema_epoch: 1,
        version: ResultVersion::Database(1),
        user: "reader".into(),
        database: Some("app".into()),
        search_path: vec!["app".into(), "public".into()],
        temporary_schema: None,
        settings_fingerprint: 0,
        mode: ExecutionMode::ExtendedQuery,
        wire_output: false,
    }
}

pub(super) fn payload(controls: &QueryExecutionControls) -> QueryResult {
    let mut builder = QueryResult::try_builder(controls).expect("builder");
    builder
        .try_push_column(&ColumnMeta::from_data_type(
            "answer",
            &cassie_core::types::DataType::BigInt,
        ))
        .expect("column");
    builder.try_push_row(&[Value::Int64(42)]).expect("answer");
    builder.try_set_command("SELECT 1").expect("command");
    builder.finish().expect("publish")
}

pub(super) const fn settings() -> CacheSettings {
    CacheSettings {
        enabled: true,
        max_entries: 128,
        max_bytes: 1_048_576,
    }
}
