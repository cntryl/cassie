use super::*;
#[test]
fn should_reject_unsupported_transaction_control_sql() {
    // Arrange
    let path = data_dir("transaction_unsupported");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(&session, "BEGIN", vec![])
            .expect("begin transaction");

        // Act
        let statement = cassie.execute_sql(
            &session,
            "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            vec![],
        );

        // Assert
        assert!(statement.is_err());
        assert!(statement.unwrap_err().to_string().contains("unsupported"));
        cassie
            .execute_sql(&session, "ROLLBACK", vec![])
            .expect("recover rejected isolation mode");

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_reject_savepoint_outside_transaction() {
    // Arrange
    let path = data_dir("transaction_savepoint_outside");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);

        // Act
        let savepoint = cassie.execute_sql(&session, "SAVEPOINT sp", vec![]);

        // Assert
        assert!(savepoint.is_err());
        assert!(savepoint
            .unwrap_err()
            .to_string()
            .contains("can only be used in transaction blocks"));

        let _ = std::fs::remove_dir_all(path);
    });
}

/// Refs #2584.
#[test]
fn should_take_an_advisory_lock_once_for_every_row() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    run("CREATE TABLE locked (id INT)");
    run("INSERT INTO locked VALUES (1), (2)");

    // Act
    run("SELECT pg_advisory_lock(7) FROM locked");
    let unlocked = [(); 3].map(|()| format!("{:?}", run("SELECT pg_advisory_unlock(7)").rows()));

    // Assert
    let answers = unlocked.map(|rows| rows.contains("true"));
    assert_eq!(answers, [true, true, false]);
}

#[test]
fn should_reject_work_after_transaction_error_until_rollback() {
    // Arrange
    let path = data_dir("transaction_failed_state");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE transaction_failed_state (title TEXT NOT NULL)",
                vec![],
            )
            .unwrap();
        cassie.execute_sql(&session, "BEGIN", vec![]).unwrap();
        let failed_insert = cassie.execute_sql(
            &session,
            "INSERT INTO transaction_failed_state (title) VALUES (NULL)",
            vec![],
        );
        assert!(failed_insert.is_err());

        // Act
        let selected = cassie.execute_sql(
            &session,
            "SELECT title FROM transaction_failed_state",
            vec![],
        );

        // Assert
        assert!(selected.is_err());
        assert!(selected
            .unwrap_err()
            .to_string()
            .contains("current transaction is aborted"));

        let _ = std::fs::remove_dir_all(path);
    });
}
