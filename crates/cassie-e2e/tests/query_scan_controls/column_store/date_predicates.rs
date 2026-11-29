use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::typed::TypedValue;
use cassie::types::Value;

fn fixture() -> (Cassie, cassie::app::CassieSession) {
    // Arrange
    let mut config = CassieRuntimeConfig::from_env().expect("configuration");
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for (table, storage) in [
        ("date_row", ""),
        ("date_column", " WITH (storage = column_store)"),
    ] {
        cassie
            .execute_sql(
                &session,
                &format!("CREATE TABLE {table} (d DATE, id INT){storage}"),
                vec![],
            )
            .expect("table");
        cassie
            .execute_sql(
                &session,
                &format!(
                    "INSERT INTO {table} VALUES \
                     ('1999-12-31', 1), ('2000-01-01', 2), ('2000-01-02', 3), \
                     ('2000-01-03', 4), ('infinity', 5), (NULL, 6)"
                ),
                vec![],
            )
            .expect("seed DATE rows");
    }
    (cassie, session)
}

fn ids(rows: &[Vec<Value>]) -> Vec<i64> {
    let mut ids = rows
        .iter()
        .map(|row| match &row[0] {
            Value::Int64(id) => *id,
            _ => panic!("expected integer id"),
        })
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

#[test]
fn should_execute_date_equality_on_column_batches() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.midge.column_vector_reads_for_diagnostics();

    // Act
    let column = cassie
        .execute_sql(
            &session,
            "SELECT id FROM date_column WHERE '2000-01-02' = d",
            vec![],
        )
        .expect("column DATE equality");
    let row = cassie
        .execute_sql(
            &session,
            "SELECT id FROM date_row WHERE '2000-01-02' = d",
            vec![],
        )
        .expect("row DATE equality oracle");
    let vector_delta = cassie
        .midge
        .column_vector_reads_for_diagnostics()
        .since(before);

    // Assert
    assert_eq!(ids(column.rows()), vec![3]);
    assert_eq!(ids(column.rows()), ids(row.rows()));
    assert!(
        vector_delta.batches > 0,
        "DATE equality must use typed batches"
    );
}

#[test]
fn should_preserve_date_range_boundaries_on_column_batches() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.midge.column_vector_reads_for_diagnostics();

    // Act
    let column = cassie
        .execute_sql(
            &session,
            "SELECT id FROM date_column WHERE d >= '2000-01-01' AND d < 'infinity'",
            vec![],
        )
        .expect("column DATE range");
    let row = cassie
        .execute_sql(
            &session,
            "SELECT id FROM date_row WHERE d >= '2000-01-01' AND d < 'infinity'",
            vec![],
        )
        .expect("row DATE range oracle");
    let vector_delta = cassie
        .midge
        .column_vector_reads_for_diagnostics()
        .since(before);

    // Assert
    assert_eq!(ids(column.rows()), vec![2, 3, 4]);
    assert_eq!(ids(column.rows()), ids(row.rows()));
    assert!(
        vector_delta.batches > 0,
        "DATE ranges must use typed batches"
    );
}

#[test]
fn should_execute_bound_date_equality_with_a_date_parameter() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.midge.column_vector_reads_for_diagnostics();

    // Act
    let column = cassie
        .execute_sql(
            &session,
            "SELECT id FROM date_column WHERE d = $1",
            vec![Value::Typed(TypedValue::Date(0))],
        )
        .expect("column bound DATE equality");
    let vector_delta = cassie
        .midge
        .column_vector_reads_for_diagnostics()
        .since(before);

    // Assert
    assert_eq!(ids(column.rows()), vec![2]);
    assert!(
        vector_delta.batches > 0,
        "DATE parameter must use typed batches"
    );
}

#[test]
fn should_filter_date_count_using_column_batches() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.midge.column_vector_reads_for_diagnostics();

    // Act
    let column = cassie
        .execute_sql(
            &session,
            "SELECT COUNT(*) FROM date_column WHERE d >= '2000-01-01' AND d < 'infinity'",
            vec![],
        )
        .expect("column filtered count");
    let row = cassie
        .execute_sql(
            &session,
            "SELECT COUNT(*) FROM date_row WHERE d >= '2000-01-01' AND d < 'infinity'",
            vec![],
        )
        .expect("row filtered count oracle");
    let vector_delta = cassie
        .midge
        .column_vector_reads_for_diagnostics()
        .since(before);

    // Assert
    assert_eq!(column.rows(), &[vec![Value::Int64(3)]]);
    assert_eq!(column.rows(), row.rows());
    assert!(
        vector_delta.batches > 0,
        "DATE filtered count must consume typed batches"
    );
    assert_eq!(
        vector_delta.row_documents_built, 0,
        "DATE filtered count must not rebuild full row documents"
    );
}
