use std::path::Path;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use super::column_fixture::IsolatedColumnFixture;
use super::workloads::{BenchContext, COLUMN_SCALING_SQL};

fn prepare_local_column_context(path: &Path) -> BenchContext {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
        .expect("create local Cassie fixture");
    let context = BenchContext::start(cassie, path.to_path_buf()).expect("start local fixture");
    for sql in [
        "CREATE TABLE bench_documents (title TEXT, body TEXT, status TEXT, score BIGINT)",
        "INSERT INTO bench_documents VALUES ('one', 'body', 'approved', 97)",
        "CREATE INDEX bench_documents_column_idx ON bench_documents USING column (title, body, status, score) WITH (segment_size = 256)",
    ] {
        context
            .cassie
            .execute_sql(&context.session, sql, vec![])
            .expect("seed the column benchmark fixture");
    }
    context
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
    let fixture =
        IsolatedColumnFixture::prepare(true, false, || prepare_local_column_context(&path))
            .expect("column case shares the scaling owner with a non-column case");
    assert_column_measurement(fixture.measurement().0);
    drop(fixture);

    // Assert
    assert!(!path.exists(), "closed fixture was not removed");
}

#[test]
fn should_clean_the_mixed_column_fixture_after_a_measurement_panics() {
    // Arrange
    let path = std::env::temp_dir().join(format!("cassie-tier5-panic-{}", uuid::Uuid::new_v4()));

    // Act
    let error = std::panic::catch_unwind(|| {
        let fixture =
            IsolatedColumnFixture::prepare(true, false, || prepare_local_column_context(&path))
                .expect("mixed owner needs an isolated column fixture");
        assert_column_measurement(fixture.measurement().0);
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
