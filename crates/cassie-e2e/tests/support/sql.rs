#![allow(unused_imports, dead_code)]
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, OpenAiRuntimeConfig};
use cassie::embeddings::NormalizedVectorRecord;
use cassie::embeddings::{openai::OpenAiConfig, DEFAULT_EMBEDDING_MODEL};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};
use std::sync::OnceLock;
use uuid::Uuid;

pub fn test_root_password() -> &'static str {
    static TEST_ROOT_PASSWORD: OnceLock<String> = OnceLock::new();
    TEST_ROOT_PASSWORD
        .get_or_init(|| Uuid::new_v4().to_string())
        .as_str()
}

/// Installs the `vector` extension in the current database through a root session.
///
/// Vector columns, casts, and wire identities require the extension; only root may
/// install it. Safe to call again after a restart because the install is idempotent.
///
/// # Panics
///
/// Panics when the root session cannot install the extension.
pub fn install_vector_extension(cassie: &Cassie) {
    let root = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &root,
            "CREATE EXTENSION IF NOT EXISTS vector VERSION '0.8.7'",
            vec![],
        )
        .unwrap_or_else(|error| panic!("install vector extension: {error}"));
}

/// Returns the installed `vector` type OID of the default database as a wire parameter OID.
///
/// # Panics
///
/// Panics when the extension is not installed or its type has no normal OID.
#[must_use]
pub fn installed_vector_oid(cassie: &Cassie) -> i32 {
    let database = cassie.create_session("root", None);
    let database = database.current_database().expect("session database");
    cassie
        .catalog
        .get_extension(database, "vector")
        .and_then(|extension| extension.vector_type_object_id)
        .and_then(cassie::catalog::object_identity::normal_oid)
        .and_then(|oid| i32::try_from(oid).ok())
        .expect("installed vector type has a normal OID")
}

#[must_use]
pub fn with_test_root_password(mut config: CassieRuntimeConfig) -> CassieRuntimeConfig {
    test_root_password().clone_into(&mut config.password);
    config
}

/// Runs a setup statement whose storage work has the default memory budget, for
/// a fixture that tests reads with a budget too small to build its index.
///
/// The storage work of a statement is charged to the outermost controls.
///
/// # Panics
///
/// Panics when the statement fails.
pub fn build_with_default_budget(
    cassie: &cassie::app::Cassie,
    session: &cassie::app::CassieSession,
    sql: &str,
) {
    use cassie_storage::adapter::QueryStorageRequest;

    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        cassie_runtime::controls::ExecutionSettings::default(),
        std::time::Instant::now(),
    );
    let _scope = cassie_storage::adapter::NativePublicationControlScope::enter(Some(
        &controls.storage_request(),
    ));
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("execute {sql}: {error}"));
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct TimeSeriesSidecarRecord {
    pub collection: String,
    pub index_name: String,
    pub id: String,
    pub bucket_key: String,
    pub timestamp: String,
    pub generation: u64,
}

/// Selects disk-backed Midge storage for tests that exercise persistence or restart recovery.
pub fn use_local_storage() {
    std::env::set_var("CASSIE_STORAGE_MODE", "local");
    std::env::set_var("CASSIE_STORAGE_PATH", data_dir("fallback"));
}

/// # Errors
///
/// Returns the underlying Cassie error if executing the fixture query fails.
pub fn new_in_memory_cassie() -> Result<Cassie, cassie_runtime::CassieError> {
    let config = with_test_root_password(CassieRuntimeConfig::from_env()?);
    Cassie::new_in_memory_with_config(config)
}

/// Opens Cassie on isolated local storage, for behavior memory storage omits,
/// such as the CF2 plan and full-text statistics caches (#1910).
///
/// # Errors
///
/// Returns the underlying Cassie error if the configuration or storage fails.
pub fn new_local_cassie(path: &str) -> Result<Cassie, cassie_runtime::CassieError> {
    let config = with_test_root_password(CassieRuntimeConfig::from_env()?);
    Cassie::new_local_with_data_dir_and_config(path, config)
}

#[must_use]
pub fn data_dir(label: &str) -> String {
    crate::support_temp_dirs::data_path(&format!("sql-{label}"))
        .to_string_lossy()
        .into_owned()
}

#[must_use]
pub fn canonical_test_collection(cassie: &Cassie, collection: &str) -> String {
    cassie
        .catalog
        .get_schema(collection)
        .map_or_else(|| collection.to_string(), |schema| schema.collection)
}

#[must_use]
pub fn canonical_test_index(cassie: &Cassie, collection: &str, index_name: &str) -> String {
    let collection = canonical_test_collection(cassie, collection);
    cassie
        .catalog
        .get_index(&collection, index_name)
        .map_or_else(|| index_name.to_string(), |index| index.name)
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
#[must_use]
pub fn openai_runtime_for_vectors() -> CassieRuntimeConfig {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.embeddings = EmbeddingsRuntimeConfig::OpenAI(OpenAiRuntimeConfig {
        config: OpenAiConfig {
            api_key: "vector-tests".to_string(),
            model: DEFAULT_EMBEDDING_MODEL.to_string(),
        },
        timeout_seconds: 1,
        max_batch_size: 1,
        max_retries: 1,
        base_url: Some("http://127.0.0.1:1".to_string()),
    });
    config
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
pub fn put_legacy_document(
    cassie: &Cassie,
    collection: &str,
    id: &str,
    payload: &serde_json::Value,
) {
    let mut tx = cassie.midge.data_tx(TransactionMode::ReadWrite).unwrap();
    tx.put(
        format!("doc:{collection}:{id}").into_bytes(),
        payload.to_string().into_bytes(),
        None,
    )
    .unwrap();
    tx.commit(WriteOptions::sync()).unwrap();
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
pub fn clear_normalized_sidecars(cassie: &Cassie, collection: &str, field: &str) {
    let prefix = cassie
        .midge
        .normalized_vector_prefix_for_diagnostics(collection, field)
        .unwrap();
    let entries = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .unwrap();
    let mut tx = cassie.midge.data_tx(TransactionMode::ReadWrite).unwrap();
    for (key, _) in entries {
        tx.delete(key).unwrap();
    }
    tx.commit(WriteOptions::sync()).unwrap();
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
#[must_use]
pub fn time_series_sidecar_records(
    cassie: &Cassie,
    collection: &str,
    index_name: &str,
) -> Vec<TimeSeriesSidecarRecord> {
    let collection = canonical_test_collection(cassie, collection);
    let index_name = canonical_test_index(cassie, &collection, index_name);
    let prefix = cassie
        .midge
        .time_series_index_prefix_for_diagnostics(&collection, &index_name)
        .unwrap();
    let generation = cassie.midge.collection_generation(&collection).unwrap();
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .unwrap()
        .into_iter()
        .filter(|(_, value)| value.is_empty())
        .map(|_| TimeSeriesSidecarRecord {
            collection: collection.clone(),
            index_name: index_name.clone(),
            id: String::new(),
            bucket_key: String::new(),
            timestamp: String::new(),
            generation,
        })
        .collect()
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
pub fn clear_time_series_sidecars(cassie: &Cassie, collection: &str, index_name: &str) {
    let collection = canonical_test_collection(cassie, collection);
    let index_name = canonical_test_index(cassie, &collection, index_name);
    let prefix = cassie
        .midge
        .time_series_index_prefix_for_diagnostics(&collection, &index_name)
        .unwrap();
    let entries = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .unwrap();
    let mut tx = cassie.midge.data_tx(TransactionMode::ReadWrite).unwrap();
    for (key, value) in entries {
        if value.is_empty() {
            tx.delete(key).unwrap();
        }
    }
    tx.commit(WriteOptions::sync()).unwrap();
}

/// # Panics
///
/// Panics if the supplied test data is invalid or a required fixture operation fails.
#[must_use]
pub fn explain_plan_text(result: &cassie_runtime::QueryResult) -> &str {
    match &result.rows()[0][0] {
        cassie::types::Value::String(plan) => plan,
        _ => panic!("expected textual plan"),
    }
}

/// # Panics
///
/// Panics if the plan does not contain the requested key and value.
pub fn assert_explain_contains(plan: &str, key: &str, value: &str) {
    let needle = format!("{key}={value}");
    assert!(
        plan.contains(&needle),
        "expected '{needle}' in plan: {plan}"
    );
}
