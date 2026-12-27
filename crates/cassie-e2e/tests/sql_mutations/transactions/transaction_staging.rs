use cassie::app::Cassie;
use cassie::types::Value;

use super::support_sql as support;
use support::data_dir;

fn with_two_collections<T>(
    label: &str,
    test: impl FnOnce(&Cassie, &cassie::app::CassieSession) -> T,
) -> T {
    let path = data_dir(label);
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_stage_a (id INT PRIMARY KEY, title TEXT)",
            vec![],
        )
        .expect("create first collection");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_stage_b (id INT PRIMARY KEY, title TEXT)",
            vec![],
        )
        .expect("create second collection");
    let result = test(&cassie, &session);
    let _ = std::fs::remove_dir_all(path);
    result
}

#[test]
fn should_stage_writes_across_collections() {
    // Arrange
    with_two_collections("transaction_stage_write", |cassie, session| {
        cassie.execute_sql(session, "BEGIN", vec![]).expect("begin");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_a (id, title) VALUES (1, 'alpha')",
                vec![],
            )
            .expect("stage first collection");

        // Act
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_b (id, title) VALUES (1, 'beta')",
                vec![],
            )
            .expect("stage second collection");
        cassie
            .execute_sql(session, "COMMIT", vec![])
            .expect("commit");

        // Assert
        assert_eq!(session.transaction_status(), "idle");
    });
}

#[test]
fn should_stage_delete_across_collections() {
    // Arrange
    with_two_collections("transaction_stage_delete", |cassie, session| {
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_b (id, title) VALUES (1, 'beta')",
                vec![],
            )
            .expect("seed second collection");
        cassie.execute_sql(session, "BEGIN", vec![]).expect("begin");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_a (id, title) VALUES (1, 'alpha')",
                vec![],
            )
            .expect("stage first collection");

        // Act
        cassie
            .execute_sql(
                session,
                "DELETE FROM transaction_stage_b WHERE title = 'beta'",
                vec![],
            )
            .expect("stage second collection delete");
        cassie
            .execute_sql(session, "COMMIT", vec![])
            .expect("commit");

        // Assert
        let rows = cassie
            .execute_sql(session, "SELECT id FROM transaction_stage_b", vec![])
            .expect("read deleted collection");
        assert_eq!(rows.rows(), [] as [std::vec::Vec<cassie::types::Value>; 0]);
    });
}

#[test]
fn should_discard_multi_collection_staged_rows_after_rollback() {
    // Arrange
    with_two_collections("transaction_stage_rollback", |cassie, session| {
        cassie.execute_sql(session, "BEGIN", vec![]).expect("begin");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_a (id, title) VALUES (1, 'alpha')",
                vec![],
            )
            .expect("stage first collection");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_b (id, title) VALUES (1, 'beta')",
                vec![],
            )
            .expect("stage second collection");

        // Act
        cassie
            .execute_sql(session, "ROLLBACK", vec![])
            .expect("rollback transaction");
        let first_rows = cassie
            .execute_sql(session, "SELECT id FROM transaction_stage_a", vec![])
            .expect("read first collection");

        // Assert
        assert_eq!(
            first_rows.rows(),
            [] as [std::vec::Vec<cassie::types::Value>; 0]
        );
        assert_eq!(session.transaction_status(), "idle");
    });
}

#[test]
fn should_recover_after_multi_collection_rollback() {
    // Arrange
    with_two_collections("transaction_stage_recovery", |cassie, session| {
        cassie.execute_sql(session, "BEGIN", vec![]).expect("begin");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_a (id, title) VALUES (1, 'alpha')",
                vec![],
            )
            .expect("stage first collection");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_b (id, title) VALUES (1, 'beta')",
                vec![],
            )
            .expect("stage second collection");
        cassie
            .execute_sql(session, "ROLLBACK", vec![])
            .expect("rollback transaction");

        // Act
        cassie
            .execute_sql(session, "BEGIN", vec![])
            .expect("begin retry");
        cassie
            .execute_sql(
                session,
                "INSERT INTO transaction_stage_b (id, title) VALUES (1, 'beta')",
                vec![],
            )
            .expect("stage collection after rollback");
        cassie
            .execute_sql(session, "COMMIT", vec![])
            .expect("commit retry");
        let rows = cassie
            .execute_sql(
                session,
                "SELECT title FROM transaction_stage_b WHERE id = 1",
                vec![],
            )
            .expect("read committed retry");

        // Assert
        assert_eq!(rows.rows(), vec![vec![Value::String("beta".to_string())]]);
    });
}

#[test]
fn should_commit_cross_collection_delete_cascade() {
    // Arrange
    let path = data_dir("transaction_stage_cascade");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_cascade_parent (id INT PRIMARY KEY, title TEXT)",
            vec![],
        )
        .expect("create parent");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_cascade_child (id INT PRIMARY KEY, parent_id INT, CONSTRAINT transaction_cascade_child_parent FOREIGN KEY (parent_id) REFERENCES transaction_cascade_parent(id) ON DELETE CASCADE)",
            vec![],
        )
        .expect("create child");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO transaction_cascade_parent (id, title) VALUES (1, 'alpha')",
            vec![],
        )
        .expect("seed parent");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO transaction_cascade_child (id, parent_id) VALUES (1, 1)",
            vec![],
        )
        .expect("seed child");
    cassie
        .execute_sql(&session, "BEGIN", vec![])
        .expect("begin");

    // Act
    cassie
        .execute_sql(
            &session,
            "DELETE FROM transaction_cascade_parent WHERE title = 'alpha'",
            vec![],
        )
        .expect("stage cross-collection cascade");
    cassie
        .execute_sql(&session, "COMMIT", vec![])
        .expect("commit cascade");

    // Assert
    let parent = cassie
        .execute_sql(
            &session,
            "SELECT id FROM transaction_cascade_parent",
            vec![],
        )
        .expect("read parent after rollback");
    let child = cassie
        .execute_sql(&session, "SELECT id FROM transaction_cascade_child", vec![])
        .expect("read child after rollback");
    assert_eq!(
        parent.rows(),
        [] as [std::vec::Vec<cassie::types::Value>; 0]
    );
    assert_eq!(child.rows(), [] as [std::vec::Vec<cassie::types::Value>; 0]);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_commit_cross_collection_update_cascade() {
    // Arrange
    let path = data_dir("transaction_stage_update_cascade");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_update_parent (id INT PRIMARY KEY, code TEXT UNIQUE, title TEXT)",
            vec![],
        )
        .expect("create parent");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE transaction_update_child (parent_code TEXT, title TEXT, CONSTRAINT transaction_update_child_parent FOREIGN KEY (parent_code) REFERENCES transaction_update_parent(code) ON UPDATE CASCADE)",
            vec![],
        )
        .expect("create child");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO transaction_update_parent (id, code, title) VALUES (1, 'one', 'alpha')",
            vec![],
        )
        .expect("seed parent");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO transaction_update_child (parent_code, title) VALUES ('one', 'child')",
            vec![],
        )
        .expect("seed child");
    cassie
        .execute_sql(&session, "BEGIN", vec![])
        .expect("begin");

    // Act
    cassie
        .execute_sql(
            &session,
            "UPDATE transaction_update_parent SET code = 'two' WHERE title = 'alpha'",
            vec![],
        )
        .expect("stage cross-collection update cascade");
    cassie
        .execute_sql(&session, "COMMIT", vec![])
        .expect("commit update cascade");

    // Assert
    let parent = cassie
        .execute_sql(
            &session,
            "SELECT code FROM transaction_update_parent",
            vec![],
        )
        .expect("read parent after rollback");
    let child = cassie
        .execute_sql(
            &session,
            "SELECT parent_code FROM transaction_update_child",
            vec![],
        )
        .expect("read child after rollback");
    assert_eq!(parent.rows(), vec![vec![Value::String("two".to_string())]]);
    assert_eq!(child.rows(), vec![vec![Value::String("two".to_string())]]);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_share_retained_write_admission_across_open_transactions() {
    // Arrange
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 64 * 1_024;
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(64 * 1_024);
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory instance");
    cassie.startup().expect("startup");
    let writer = cassie.create_session("tester", None);
    let contender = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &writer,
            "CREATE TABLE reserved_writes (id INT, note TEXT)",
            vec![],
        )
        .expect("create table");
    for session in [&writer, &contender] {
        cassie.execute_sql(session, "BEGIN", vec![]).expect("begin");
    }
    let sql = "INSERT INTO reserved_writes VALUES ($1, $2)";
    let insert = |session, id| {
        cassie.execute_sql(
            session,
            sql,
            vec![Value::Int64(id), Value::String("x".repeat(8 * 1_024))],
        )
    };

    // Act
    insert(&writer, 1).expect("first fitting write");
    let first_live = cassie.metrics()["query"]["shared_current_accounted_memory_bytes"]
        .as_u64()
        .expect("live accounting");
    for id in 2..=10 {
        if let Err(error) = insert(&contender, id) {
            assert_eq!(error.descriptor().sql_state, "54000");
            break;
        }
    }
    let contender_status = contender.transaction_status();
    cassie
        .execute_sql(&contender, "ROLLBACK", vec![])
        .expect("rollback contender");
    cassie
        .execute_sql(&writer, "ROLLBACK", vec![])
        .expect("rollback writer");
    let live_after_rollback = cassie.metrics()["query"]["shared_current_accounted_memory_bytes"]
        .as_u64()
        .expect("live accounting");
    cassie
        .execute_sql(&contender, "BEGIN", vec![])
        .expect("begin again after the refused transaction");
    insert(&contender, 11).expect("same session can stage the original payload again");
    cassie
        .execute_sql(&contender, "ROLLBACK", vec![])
        .expect("rollback the recovered staged write");
    cassie
        .execute_sql(
            &contender,
            "INSERT INTO reserved_writes VALUES (12, 'recovered')",
            vec![],
        )
        .expect("same session can publish a fitting write again");

    // Assert
    assert!(first_live >= 8 * 1_024);
    assert_eq!(contender_status, "failed");
    assert_eq!(live_after_rollback, 0);
    let result = cassie
        .execute_sql(&contender, "SELECT id FROM reserved_writes", vec![])
        .expect("committed rows");
    assert_eq!(result.rows(), &[vec![Value::Int64(12)]]);
}

#[test]
fn should_track_conflict_intent_memory_through_savepoint_retirement() {
    // Arrange
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(128 * 1_024);
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory instance");
    cassie.startup().expect("startup");
    let writer = cassie.create_session("tester", None);
    let execute = |sql| {
        cassie
            .execute_sql(&writer, sql, vec![])
            .expect("execute SQL")
    };
    let live = || {
        cassie.metrics()["query"]["shared_current_accounted_memory_bytes"]
            .as_u64()
            .expect("live accounting")
    };
    execute("CREATE TABLE intent_owners (id INT PRIMARY KEY, note TEXT)");
    let insert = |conflict| {
        let sql = if conflict {
            "INSERT INTO intent_owners VALUES (1, $1) ON CONFLICT (id) DO NOTHING"
        } else {
            "INSERT INTO intent_owners VALUES (1, $1)"
        };
        cassie
            .execute_sql(&writer, sql, vec![Value::String("x".repeat(8 * 1_024))])
            .expect("stage insert")
    };

    // Act
    execute("BEGIN");
    insert(false);
    let row_only = live();
    execute("ROLLBACK");

    execute("BEGIN");
    execute("SAVEPOINT clean");
    let clean = live();
    execute("SAVEPOINT retained");
    let retained_charge = live() - clean;
    execute("RELEASE SAVEPOINT retained");
    insert(true);
    let row_and_intent = live() - clean;
    execute("SAVEPOINT retained");
    let with_savepoint = live() - clean;
    execute("ROLLBACK TO SAVEPOINT retained");
    let restored = live() - clean;
    execute("ROLLBACK TO SAVEPOINT clean");
    let retired = live();
    insert(true);
    execute("COMMIT");
    let after_commit = live();
    let result = execute("SELECT id FROM intent_owners");

    // Assert
    assert!(row_only > 0, "the ordinary staged write must be tracked");
    assert!(
        row_and_intent >= row_only + 8 * 1_024,
        "row-only accounting was {row_only} bytes, including the intent it was {row_and_intent} bytes"
    );
    assert!(clean > 0);
    assert!(retained_charge > 0);
    assert_eq!(with_savepoint, row_and_intent + retained_charge);
    assert_eq!(restored, with_savepoint);
    assert_eq!(retired, clean);
    assert_eq!(after_commit, 0);
    assert_eq!(result.rows(), &[vec![Value::Int64(1)]]);
}

#[test]
fn should_retire_conflict_intent_on_disconnect() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(
        cassie::config::CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(128 * 1_024);
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory instance");
    cassie.startup().expect("startup");
    let writer = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE disconnected_intents (id INT PRIMARY KEY)",
        "BEGIN",
        "INSERT INTO disconnected_intents VALUES (1) ON CONFLICT (id) DO NOTHING",
        "SAVEPOINT retained",
    ] {
        cassie.execute_sql(&writer, sql, vec![]).expect("setup");
    }

    let live = || {
        cassie
            .runtime()
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes
    };
    let retained = live();

    // Act
    drop(writer);
    let released = live();
    let reader = cassie.create_session("tester", None);
    let result = cassie
        .execute_sql(&reader, "SELECT id FROM disconnected_intents", vec![])
        .expect("read committed rows");

    // Assert
    assert_eq!(result.rows(), &[] as &[Vec<Value>]);
    assert!(
        retained > 0,
        "the disconnected transaction must have owned memory"
    );
    assert_eq!(released, 0);
}

#[test]
fn should_restore_discarded_conflict_intents_from_a_savepoint() {
    // Arrange
    with_two_collections("transaction_stage_truncate_intents", |cassie, session| {
        let execute = |sql| {
            cassie
                .execute_sql(session, sql, vec![])
                .expect("execute SQL")
        };
        execute("BEGIN");
        execute("INSERT INTO transaction_stage_a VALUES (1, 'first') ON CONFLICT (id) DO NOTHING");
        execute("INSERT INTO transaction_stage_b VALUES (2, 'second') ON CONFLICT (id) DO NOTHING");
        execute("SAVEPOINT before_truncate");

        // Act
        execute("TRUNCATE transaction_stage_a");
        let private_a = execute("SELECT id FROM transaction_stage_a");
        let private_b = execute("SELECT id FROM transaction_stage_b");
        execute("ROLLBACK TO SAVEPOINT before_truncate");
        let restored = execute("SELECT id FROM transaction_stage_a");
        execute("TRUNCATE transaction_stage_a");
        execute("COMMIT");
        let committed_a = execute("SELECT id FROM transaction_stage_a");
        let committed_b = execute("SELECT id FROM transaction_stage_b");

        // Assert
        assert_eq!(private_a.rows(), &[] as &[Vec<Value>]);
        assert_eq!(private_b.rows(), &[vec![Value::Int64(2)]]);
        assert_eq!(restored.rows(), &[vec![Value::Int64(1)]]);
        assert_eq!(committed_a.rows(), &[] as &[Vec<Value>]);
        assert_eq!(committed_b.rows(), &[vec![Value::Int64(2)]]);
    });
}
