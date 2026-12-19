use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;

use super::owned_benchmark_storage::OwnedBenchmarkStorage;
use super::workloads::{BenchContext, COLUMN_SCALING_SQL};

fn prepare_local_column_context(
    path: PathBuf,
    observe_open: &mut dyn FnMut(&Cassie),
) -> Result<BenchContext, CassieError> {
    let cassie = Cassie::new_local_with_data_dir_and_config(&path, CassieRuntimeConfig::default())?;
    observe_open(&cassie);
    let context = BenchContext::start(cassie, path)?;
    for sql in [
        "CREATE TABLE bench_documents (title TEXT, body TEXT, status TEXT, score BIGINT)",
        "INSERT INTO bench_documents VALUES ('one', 'body', 'approved', 97)",
        "CREATE INDEX bench_documents_column_idx ON bench_documents USING column (title, body, status, score) WITH (segment_size = 256)",
    ] {
        context.cassie.execute_sql(&context.session, sql, vec![])?;
    }
    Ok(context)
}

fn assert_column_measurement(context: &BenchContext) {
    assert!(
        context.data_dir.is_dir(),
        "measurement lost its storage directory"
    );
    let query = context
        .cassie
        .execute_sql(&context.session, COLUMN_SCALING_SQL, vec![])
        .expect("execute the column scaling query");
    assert_eq!(
        query.rows(),
        [[Value::String("one".to_owned()), Value::Int64(97)]]
    );
}

#[test]
fn should_keep_the_mixed_column_fixture_through_measurement() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-tier5-column-{}", uuid::Uuid::new_v4()));

    // Act
    let mut fixture = OwnedBenchmarkStorage::prepare(path.clone(), prepare_local_column_context)
        .expect("column case shares the scaling owner with a non-column case");
    assert_column_measurement(fixture.context());
    fixture
        .close()
        .expect("shut down the isolated column fixture");

    // Assert
    assert!(!path.exists(), "closed fixture was not removed");
}

#[test]
fn should_clean_the_mixed_column_fixture_after_a_measurement_panics() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-tier5-panic-{}", uuid::Uuid::new_v4()));

    // Act
    let error = std::panic::catch_unwind(|| {
        let fixture = OwnedBenchmarkStorage::prepare(path.clone(), prepare_local_column_context)
            .expect("mixed owner needs an isolated column fixture");
        assert_column_measurement(fixture.context());
        std::panic::panic_any("injected measurement failure");
    })
    .expect_err("measurement failure should unwind");

    // Assert
    assert_eq!(
        error.downcast_ref::<&str>(),
        Some(&"injected measurement failure")
    );
    assert!(!path.exists(), "failed fixture was not removed");
}

#[test]
fn should_clean_the_mixed_column_fixture_after_setup_fails() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-tier5-setup-{}", uuid::Uuid::new_v4()));

    // Act
    let result = OwnedBenchmarkStorage::prepare(path.clone(), |dir, observe_open| {
        let context = prepare_local_column_context(dir, observe_open)?;
        assert_column_measurement(&context);
        Err(CassieError::Execution(
            "injected fixture setup failure".to_owned(),
        ))
    });

    // Assert
    assert!(matches!(
        result,
        Err(CassieError::Execution(ref error)) if error == "injected fixture setup failure"
    ));
    assert!(!path.exists(), "partially prepared fixture was not removed");
}
