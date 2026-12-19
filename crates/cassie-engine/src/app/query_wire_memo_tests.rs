use super::*;
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::DataType;
use cassie_runtime::controls::QueryCancellationHandle;

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE wire_memo (id INT PRIMARY KEY, n BIGINT)",
            vec![],
        )
        .expect("create table");
    cassie
        .execute_sql(&session, "INSERT INTO wire_memo VALUES (1, 10)", vec![])
        .expect("insert row");
    (cassie, session)
}

fn wire_columns(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<(String, i64)> {
    cassie
        .execute_pgwire_sql_with_cancellation(session, (sql, sql), &QueryCancellationHandle::new())
        .expect("pgwire query")
        .columns()
        .iter()
        .map(|column| (column.name.clone(), column.type_oid))
        .collect()
}

fn key(declared_oids: &[i32]) -> WireColumnsKey {
    WireColumnsKey {
        revision: 7,
        database: "cassie".to_string(),
        search_path: vec!["public".to_string()],
        declared_oids: declared_oids.to_vec(),
    }
}

fn columns(name: &str) -> Vec<ColumnMeta> {
    vec![ColumnMeta::from_data_type(name, &DataType::BigInt)]
}

#[test]
fn should_describe_a_cached_plan_without_deriving_its_columns_again() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT id, n * 2 AS doubled FROM wire_memo";
    let first = wire_columns(&cassie, &session, sql);
    let derived = derivations();

    // Act
    let second = wire_columns(&cassie, &session, sql);

    // Assert
    assert_eq!(derivations(), derived, "the cached plan kept its columns");
    assert_eq!(second, first);
}

#[test]
fn should_describe_new_columns_after_the_table_changes() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT * FROM wire_memo";
    let before = wire_columns(&cassie, &session, sql);
    cassie
        .execute_sql(
            &session,
            "ALTER TABLE wire_memo ADD COLUMN label TEXT",
            vec![],
        )
        .expect("add column");

    // Act
    let after = wire_columns(&cassie, &session, sql);

    // Assert
    assert_eq!(before.len(), 2);
    assert_eq!(
        after
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["id", "n", "label"]
    );
}

#[test]
fn should_reuse_columns_derived_under_the_same_key() {
    // Arrange
    let memo = PlanOutputMemo::default();
    memoized_wire_columns(&memo, Some(key(&[])), || Ok(columns("first"))).expect("first");

    // Act
    let reused =
        memoized_wire_columns(&memo, Some(key(&[])), || Ok(columns("second"))).expect("reuse");

    // Assert
    assert_eq!(reused[0].name, "first");
}

#[test]
fn should_derive_columns_again_for_other_declared_parameter_types() {
    // Arrange
    let memo = PlanOutputMemo::default();
    memoized_wire_columns(&memo, Some(key(&[])), || Ok(columns("untyped"))).expect("first");

    // Act
    let typed =
        memoized_wire_columns(&memo, Some(key(&[20])), || Ok(columns("typed"))).expect("typed");

    // Assert
    assert_eq!(typed[0].name, "typed");
}

#[test]
fn should_derive_columns_again_after_a_failed_derivation() {
    // Arrange
    let memo = PlanOutputMemo::default();
    let failed = memoized_wire_columns(&memo, Some(key(&[])), || {
        Err(CassieError::Execution("transient".to_string()))
    });

    // Act
    let derived =
        memoized_wire_columns(&memo, Some(key(&[])), || Ok(columns("derived"))).expect("derive");

    // Assert
    assert!(failed.is_err());
    assert_eq!(derived[0].name, "derived");
}

#[test]
fn should_derive_unkeyed_columns_on_every_execution() {
    // Arrange
    let memo = PlanOutputMemo::default();
    memoized_wire_columns(&memo, None, || Ok(columns("first"))).expect("first");

    // Act
    let second = memoized_wire_columns(&memo, None, || Ok(columns("second"))).expect("second");

    // Assert
    assert_eq!(second[0].name, "second");
}
