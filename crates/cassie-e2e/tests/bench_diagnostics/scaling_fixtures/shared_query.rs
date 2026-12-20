use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig};
use cassie::types::Value;
use cassie_runtime::CassieError;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;

use super::owned_benchmark_storage::OwnedBenchmarkStorage;
use super::workloads::{BenchContext, RELATIONAL_SCALING_SQL};

const SHARED_SCALES: [&str; 2] = ["10k", "250k"];

fn prepare_local_query_context(
    path: PathBuf,
    observe_open: &mut dyn FnMut(&Cassie),
) -> Result<BenchContext, CassieError> {
    let cassie = Cassie::new_local_with_data_dir_and_config(&path, CassieRuntimeConfig::default())?;
    observe_open(&cassie);
    let context = BenchContext::start(cassie, path)?;
    for sql in [
        "CREATE TABLE bench_documents (id TEXT, title TEXT, score BIGINT)",
        "INSERT INTO bench_documents VALUES ('one', 'title', 60)",
    ] {
        context.cassie.execute_sql(&context.session, sql, vec![])?;
    }
    Ok(context)
}

fn assert_final_query(context: &BenchContext) {
    let query = context
        .cassie
        .execute_sql(
            &context.session,
            RELATIONAL_SCALING_SQL,
            vec![Value::Int64(40)],
        )
        .expect("execute the shared scaling query");
    assert_eq!(
        query.rows(),
        [[
            Value::String("one".to_owned()),
            Value::String("title".to_owned())
        ]]
    );
    assert!(
        context.data_dir.is_dir(),
        "the final query lost its data directory"
    );
}

#[test]
fn should_remove_each_shared_query_fixture_after_storage_shutdown() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-shared-query-success");

    // Act
    for scale in SHARED_SCALES {
        let path = directory.path().join(format!("tier5-query-{scale}"));
        let mut fixture = OwnedBenchmarkStorage::prepare(path.clone(), prepare_local_query_context)
            .expect("prepare the shared query fixture");
        let runtime = Arc::clone(fixture.context().cassie.runtime());
        let storage = Arc::downgrade(&fixture.context().cassie.midge);
        assert_final_query(fixture.context());
        fixture.close().expect("shut down the shared query fixture");

        // Assert
        assert_eq!(runtime.snapshot().runtime.shutdown_total, 1, "{scale}");
        assert!(storage.upgrade().is_none(), "{scale} storage is still live");
        assert!(!path.exists(), "{scale} fixture directory was retained");
    }
}

#[test]
fn should_remove_each_shared_query_fixture_when_measurement_panics() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-shared-query-panic");

    // Act
    for scale in SHARED_SCALES {
        let path = directory.path().join(format!("tier5-query-{scale}"));
        let failure = std::panic::catch_unwind(|| {
            let fixture = OwnedBenchmarkStorage::prepare(path.clone(), prepare_local_query_context)
                .expect("prepare the shared query fixture");
            assert_final_query(fixture.context());
            std::panic::panic_any("injected shared query measurement failure");
        })
        .expect_err("measurement failure should unwind");

        // Assert
        assert_eq!(
            failure.downcast_ref::<&str>(),
            Some(&"injected shared query measurement failure")
        );
        assert!(!path.exists(), "{scale} fixture directory was retained");
    }
}

#[test]
fn should_remove_each_shared_query_fixture_when_setup_fails() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-shared-query-setup");

    // Act
    for scale in SHARED_SCALES {
        let path = directory.path().join(format!("tier5-query-{scale}"));
        let mut storage = None;
        let result = OwnedBenchmarkStorage::prepare(path.clone(), |path, observe_open| {
            let context = prepare_local_query_context(path, observe_open)?;
            storage = Some(Arc::downgrade(&context.cassie.midge));
            assert!(
                context.data_dir.is_dir(),
                "{scale} setup lost its data directory"
            );
            Err(CassieError::Execution(
                "injected shared query setup failure".to_owned(),
            ))
        });

        // Assert
        assert!(matches!(
            result,
            Err(CassieError::Execution(ref error)) if error == "injected shared query setup failure"
        ));
        assert!(
            storage
                .expect("setup opened local storage")
                .upgrade()
                .is_none(),
            "{scale} storage is still live"
        );
        assert!(
            !path.exists(),
            "{scale} partially prepared directory was retained"
        );
    }
}

#[test]
fn should_keep_shared_query_files_until_the_last_native_owner_releases_them() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-shared-query-retained-storage");
    let path = directory.path().join("tier5-query-10k");
    let mut fixture = OwnedBenchmarkStorage::prepare(path.clone(), prepare_local_query_context)
        .expect("prepare the shared query fixture");
    let surviving_owner = Arc::clone(&fixture.context().cassie.midge);
    assert_final_query(fixture.context());

    // Act
    let failure = fixture
        .close()
        .expect_err("a remaining native owner prevents shutdown");

    // Assert
    assert!(failure
        .to_string()
        .contains("requires exclusive adapter ownership"));
    assert!(
        path.join("FORMAT").is_file(),
        "live native files were removed"
    );
    surviving_owner
        .shutdown_owned_for_test(Duration::from_secs(5))
        .expect("shut down the last native owner before temporary directory cleanup");
}

#[test]
fn should_keep_shared_query_files_when_local_construction_fails_before_observation() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-shared-query-constructor-failure");
    let path = directory.path().join("tier5-query-250k");
    std::fs::create_dir_all(&path).expect("allocate the empty benchmark directory");
    let config = CassieRuntimeConfig {
        embeddings: EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
            model: String::new(),
            dimensions: 2,
        }),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let mut observed = false;
    let result = OwnedBenchmarkStorage::prepare(path.clone(), |path, observe_open| {
        let cassie = Cassie::new_local_with_data_dir_and_config(&path, config)?;
        observed = true;
        observe_open(&cassie);
        BenchContext::start(cassie, path)
    });

    // Assert
    assert!(matches!(
        result,
        Err(CassieError::InvalidEmbedding(message)) if message == "local embedding model is required"
    ));
    assert!(!observed, "the failing constructor returned an open Cassie");
    assert!(
        path.join("FORMAT").is_file(),
        "unobserved native files were removed"
    );
}
