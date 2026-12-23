use super::*;
use std::time::Instant;

fn fallback_fixture() -> (std::path::PathBuf, Cassie, CassieSession) {
    let path = std::env::temp_dir().join(format!("cassie-typed-fallback-{}", uuid::Uuid::new_v4()));
    let cassie = Cassie::new_with_data_dir(path.to_str().expect("path")).expect("Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE fallback (n BIGINT,label TEXT)",
        "INSERT INTO fallback (n,label) VALUES (2,'keep'),(2,'omit'),(3,'keep'),(NULL,'keep')",
        "CREATE INDEX fallback_idx ON fallback USING column (n,label) WITH (segment_size = 2)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("setup");
    }
    (path, cassie, session)
}

#[test]
fn should_keep_excluded_aggregate_combinations_on_existing_fallback() {
    // Arrange
    let _scan_control_guard =
        cassie_runtime::controls::scan_control::query_scan_control_test_guard();
    let (path, cassie, session) = fallback_fixture();
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    // Act
    for (sql, params, expected) in [
        (
            "SELECT DISTINCT COUNT(n) AS counted FROM fallback",
            vec![],
            Value::Int64(3),
        ),
        (
            "SELECT SUM(n ORDER BY n DESC) AS total FROM fallback",
            vec![],
            Value::Int64(7),
        ),
    ] {
        let statement = crate::sql::parse_statement(sql).expect("statement");
        let plan =
            super::super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
                .expect("plan");
        let declined = try_execute(
            &cassie,
            Some(&session),
            &plan,
            &[],
            &std::collections::HashMap::new(),
            &controls,
        )
        .expect("controlled decline");
        let result = cassie
            .execute_sql(&session, sql, params)
            .expect("existing fallback");
        // Assert
        assert!(declined.is_none(), "{sql}");
        assert_eq!(result.rows(), vec![vec![expected]], "{sql}");
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
    let grouped_sql = "SELECT n,COUNT(*) AS counted FROM fallback GROUP BY n HAVING COUNT(*) > 0";
    let statement = crate::sql::parse_statement(grouped_sql).expect("statement");
    let plan =
        super::super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
            .expect("plan");
    assert!(try_execute(
        &cassie,
        Some(&session),
        &plan,
        &[],
        &std::collections::HashMap::new(),
        &controls
    )
    .expect("grouped typed aggregate")
    .is_some());
    let grouped = cassie
        .execute_sql(&session, grouped_sql, vec![])
        .expect("grouped fallback");
    assert_eq!(grouped.rows().len(), 3);
    assert!(grouped
        .rows()
        .contains(&vec![Value::Int64(2), Value::Int64(2)]));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    drop((session, cassie));
    std::fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn should_preserve_encoded_aggregate_identities_without_non_null_inputs() {
    // Arrange
    let _scan_control_guard =
        cassie_runtime::controls::scan_control::query_scan_control_test_guard();
    let (path, cassie, session) = fallback_fixture();
    // Act
    for (predicate, expected) in [
        (
            "n IS NULL",
            vec![
                Value::Int64(1),
                Value::Int64(0),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ],
        ),
        (
            "n > 99",
            vec![
                Value::Int64(0),
                Value::Int64(0),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ],
        ),
    ] {
        let result = cassie.execute_sql(&session,&format!("SELECT COUNT(*),COUNT(n),SUM(n),AVG(n),MIN(n),MAX(n) FROM fallback WHERE {predicate}"),vec![]).expect("native empty/null handoff");
        // Assert
        assert_eq!(result.rows(), vec![expected]);
        assert_eq!(result.columns()[0].type_oid, 20);
        assert_eq!(result.columns()[1].type_oid, 20);
    }
    drop((session, cassie));
    std::fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn should_preserve_session_visibility_through_encoded_aggregation() {
    // Arrange
    let _scan_control_guard =
        cassie_runtime::controls::scan_control::query_scan_control_test_guard();
    let (path, cassie, session) = fallback_fixture();
    // Act
    cassie
        .execute_sql(&session, "BEGIN", vec![])
        .expect("begin");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO fallback (n,label) VALUES (11,'keep')",
            vec![],
        )
        .expect("overlay");
    let before = cassie.runtime.snapshot();
    let own = cassie
        .execute_sql(
            &session,
            "SELECT SUM(n) FROM fallback WHERE n IS NOT NULL",
            vec![],
        )
        .expect("own overlay");
    let other = cassie.create_session("tester", None);
    let committed = cassie
        .execute_sql(
            &other,
            "SELECT SUM(n) FROM fallback WHERE n IS NOT NULL",
            vec![],
        )
        .expect("committed snapshot");
    // Assert
    assert_eq!(own.rows(), vec![vec![Value::Int64(18)]]);
    assert_eq!(committed.rows(), vec![vec![Value::Int64(7)]]);
    assert!(
        cassie
            .runtime
            .snapshot()
            .aggregate_acceleration
            .direct_scans
            > before.aggregate_acceleration.direct_scans,
        "unmodified session can use direct encoded aggregate acceleration"
    );
    cassie
        .execute_sql(&session, "ROLLBACK", vec![])
        .expect("rollback");
    drop((other, session, cassie));
    std::fs::remove_dir_all(path).expect("cleanup");
}
