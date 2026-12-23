use cassie::types::Value;
use std::path::PathBuf;

fn data_dir(name: &str) -> PathBuf {
    crate::support_temp_dirs::data_path(&format!("upsert-{name}"))
}

fn issue_1621_rows() -> (String, String, Vec<Value>) {
    let mut params = Vec::new();
    let rows = (0..200)
        .map(|index| {
            let base = index * 10;
            params.extend([
                Value::String(format!("a-{index}")),
                Value::String(format!("b-{index}")),
                Value::String(format!("c-{index}")),
                Value::String(format!("d-{index}")),
                Value::String(format!("e-{index}")),
                Value::String(format!("f-{index}")),
                Value::Bool(base % 2 == 0),
                Value::Bool(base % 3 == 0),
                Value::Bool(base % 5 == 0),
                Value::Bool(base % 7 == 0),
            ]);
            (base + 1..=base + 10)
                .map(|parameter| format!("${parameter}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .map(|row| format!("({row})"))
        .collect::<Vec<_>>()
        .join(",");
    let literal_rows = (0..200)
        .map(|index| {
            format!(
                "('a-{index}','b-{index}','c-{index}','d-{index}','e-{index}','f-{index}',{}, {}, {}, {})",
                index % 2 == 0,
                index % 3 == 0,
                index % 5 == 0,
                index % 7 == 0
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    (rows, literal_rows, params)
}

#[test]
fn should_complete_multi_row_composite_key_do_nothing_within_default_budget() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE issue_1621_upsert (
                a TEXT NOT NULL, b TEXT NOT NULL, c TEXT NOT NULL,
                d TEXT NOT NULL, e TEXT NOT NULL, f TEXT NOT NULL,
                g BOOLEAN NOT NULL, h BOOLEAN NOT NULL, i BOOLEAN NOT NULL,
                j BOOLEAN NOT NULL,
                PRIMARY KEY (a, b, c, d, e, f))",
            vec![],
        )
        .expect("create composite-key table");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX issue_1621_upsert_ab ON issue_1621_upsert (a, b)",
            vec![],
        )
        .expect("create secondary index");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX issue_1621_upsert_abdf ON issue_1621_upsert (a, b, d, f)",
            vec![],
        )
        .expect("create composite secondary index");
    let (rows, literal_rows, params) = issue_1621_rows();

    // Act
    let literal_result = cassie.execute_sql(
        &session,
        &format!(
            "INSERT INTO issue_1621_upsert VALUES {literal_rows} \
             ON CONFLICT (a, b, c, d, e, f) DO NOTHING"
        ),
        vec![],
    );
    let literal_result =
        literal_result.expect("literal multi-row composite upsert should stay within budget");
    assert_eq!(literal_result.command(), "INSERT 0 200");

    let result = cassie.execute_sql(
        &session,
        &format!(
            "INSERT INTO issue_1621_upsert VALUES {rows} \
             ON CONFLICT (a, b, c, d, e, f) DO NOTHING"
        ),
        params,
    );

    // Assert
    let result = result.unwrap_or_else(|error| {
        panic!(
            "multi-row composite upsert should stay within budget: {error}; \
             peak={}; current={}",
            cassie.metrics()["query"]["peak_accounted_memory_bytes"],
            cassie.metrics()["query"]["current_accounted_memory_bytes"]
        )
    });
    assert_eq!(result.command(), "INSERT 0 0");
    assert_eq!(
        cassie
            .execute_sql(&session, "SELECT COUNT(*) FROM issue_1621_upsert", vec![],)
            .expect("count inserted rows")
            .rows(),
        vec![vec![Value::Int64(200)]]
    );
}

#[test]
fn should_admit_waiting_json_upserts_before_building_rows() {
    // Arrange
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 32 * 1_024;
    let fixture = cassie_test_support::support_sql_fixture::sql_fixture_with_config(
        "json-waiting-upsert-memory",
        &["CREATE TABLE json_waiting_upsert (id INT PRIMARY KEY, doc JSONB)"],
        config,
    );
    let document = (0..100)
        .map(|index| format!("\"k{index}\":{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO json_waiting_upsert VALUES (1, '{{{document}}}') \
         ON CONFLICT (id) DO NOTHING"
    );

    // Act
    let denied = fixture.execute(&sql);

    // Assert
    assert!(denied
        .expect_err("compact JSON decode bound must be admitted first")
        .to_string()
        .contains("query memory budget exceeded"));
    assert_eq!(fixture.rows("SELECT id FROM json_waiting_upsert").len(), 0);
}

#[test]
fn should_upsert_when_conflict_key_has_a_noncanonical_input_shape() {
    // Arrange
    let path = data_dir("canonical_conflict_keys");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            cassie.startup().unwrap();
            let session = cassie.create_session("tester", None);
            cassie.execute_sql(&session, "CREATE TABLE canonical_float (k FLOAT UNIQUE, v INT)", vec![]).unwrap();
            cassie.execute_sql(&session, "CREATE TABLE canonical_date (k DATE UNIQUE, v INT)", vec![]).unwrap();
            cassie.execute_sql(&session, "CREATE TABLE canonical_timestamp (k TIMESTAMP UNIQUE, v INT)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO canonical_float VALUES (1.0, 1)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO canonical_date VALUES ('2024-01-01', 1)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO canonical_timestamp VALUES ('2024-01-01T00:00:00Z', 1)", vec![]).unwrap();

            // Act
            let float_update = cassie.execute_sql(&session, "INSERT INTO canonical_float VALUES (1, 2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", vec![]);
            let date_update = cassie.execute_sql(&session, "INSERT INTO canonical_date VALUES ('2024-1-1', 2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", vec![]);
            let timestamp_update = cassie.execute_sql(&session, "INSERT INTO canonical_timestamp VALUES ('2024-01-01 00:00:00', 2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", vec![]);

            // Assert
            assert!(float_update.is_ok(), "FLOAT conflict should update");
            assert!(date_update.is_ok(), "DATE conflict should update");
            assert!(timestamp_update.is_ok(), "TIMESTAMP conflict should update");
            for table in ["canonical_float", "canonical_date", "canonical_timestamp"] {
                let rows = cassie
                    .execute_sql(&session, &format!("SELECT v FROM {table}"), vec![])
                    .unwrap();
                assert_eq!(rows.rows(), vec![vec![Value::Int64(2)]], "table {table}");
            }
            let float_nothing = cassie.execute_sql(&session, "INSERT INTO canonical_float VALUES (1, 3) ON CONFLICT (k) DO NOTHING", vec![]);
            assert!(float_nothing.is_ok(), "FLOAT DO NOTHING should suppress conflict");
            let date_nothing = cassie.execute_sql(&session, "INSERT INTO canonical_date VALUES ('2024-1-1', 3) ON CONFLICT (k) DO NOTHING", vec![]);
            assert!(date_nothing.is_ok(), "DATE DO NOTHING should suppress conflict");
            let timestamp_nothing = cassie.execute_sql(&session, "INSERT INTO canonical_timestamp VALUES ('2024-01-01 00:00:00', 3) ON CONFLICT (k) DO NOTHING", vec![]);
            assert!(timestamp_nothing.is_ok(), "TIMESTAMP DO NOTHING should suppress conflict");
            assert_eq!(float_nothing.unwrap().command(), "INSERT 0 0");
            assert_eq!(date_nothing.unwrap().command(), "INSERT 0 0");
            assert_eq!(timestamp_nothing.unwrap().command(), "INSERT 0 0");
            for table in ["canonical_float", "canonical_date", "canonical_timestamp"] {
                let rows = cassie
                    .execute_sql(&session, &format!("SELECT v FROM {table}"), vec![])
                    .unwrap();
                assert_eq!(rows.rows(), vec![vec![Value::Int64(2)]], "table {table}");
            }

            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_update_conflicting_row_given_parameters_excluded_filter_and_returning() {
    // Arrange
    let path = data_dir("update");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            cassie.startup().unwrap();
            let session = cassie.create_session("tester", None);
            cassie.execute_sql(&session, "CREATE TABLE upsert_docs (id INT PRIMARY KEY, tenant TEXT, title TEXT, note TEXT)", vec![]).unwrap();
            cassie.execute_sql(&session, "CREATE UNIQUE INDEX upsert_tenant_title ON upsert_docs (tenant, title)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO upsert_docs (id, tenant, title, note) VALUES (1, 'a', 'one', 'keep')", vec![]).unwrap();

            // Act
            let result = cassie.execute_sql(
                &session,
                "INSERT INTO upsert_docs (id, tenant, title) VALUES ($1, $2, $3) ON CONFLICT (tenant, title) DO UPDATE SET title = excluded.title WHERE upsert_docs.title = excluded.title RETURNING title, note",
                vec![Value::Int64(1), Value::String("a".into()), Value::String("one".into())],
            ).unwrap();

            // Assert
            assert_eq!(result.command(), "INSERT 0 1");
            assert_eq!(result.rows(), vec![vec![Value::String("one".into()), Value::String("keep".into())]]);
            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_reject_invalid_conflict_update_before_mutation() {
    // Arrange
    let path = data_dir("binding");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            cassie.startup().unwrap();
            let session = cassie.create_session("tester", None);
            cassie.execute_sql(&session, "CREATE TABLE upsert_bind (id INT PRIMARY KEY, title TEXT)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO upsert_bind VALUES (1, 'alpha')", vec![]).unwrap();

            // Act
            let unknown = cassie.execute_sql(&session, "INSERT INTO upsert_bind VALUES (1, 'beta') ON CONFLICT (id) DO UPDATE SET title = excluded.missing", vec![]);
            let duplicate = cassie.execute_sql(&session, "INSERT INTO upsert_bind VALUES (1, 'beta') ON CONFLICT (id) DO UPDATE SET title = excluded.title, title = 'again'", vec![]);
            let non_unique = cassie.execute_sql(&session, "INSERT INTO upsert_bind VALUES (2, 'alpha') ON CONFLICT (title) DO UPDATE SET title = excluded.title", vec![]);
            let rows = cassie.execute_sql(&session, "SELECT title FROM upsert_bind", vec![]).unwrap();

            // Assert
            assert!(unknown.unwrap_err().to_string().contains("excluded.missing"));
            assert!(duplicate.unwrap_err().to_string().contains("duplicated"));
            assert!(non_unique.unwrap_err().to_string().contains("does not match"));
            assert_eq!(rows.rows(), vec![vec![Value::String("alpha".into())]]);
            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_persist_only_committed_upsert_given_rollback_then_commit() {
    // Arrange
    let path = data_dir("transactions");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            cassie.startup().unwrap();
            let session = cassie.create_session("tester", None);
            cassie.execute_sql(&session, "CREATE TABLE upsert_tx (id INT PRIMARY KEY, title TEXT)", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO upsert_tx VALUES (1, 'alpha')", vec![]).unwrap();

            // Act
            cassie.execute_sql(&session, "BEGIN", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO upsert_tx VALUES (1, 'beta') ON CONFLICT (id) DO UPDATE SET title = excluded.title", vec![]).unwrap();
            let during = cassie.execute_sql(&session, "SELECT title FROM upsert_tx", vec![]).unwrap();
            cassie.execute_sql(&session, "ROLLBACK", vec![]).unwrap();
            let rolled_back = cassie.execute_sql(&session, "SELECT title FROM upsert_tx", vec![]).unwrap();
            cassie.execute_sql(&session, "BEGIN", vec![]).unwrap();
            cassie.execute_sql(&session, "INSERT INTO upsert_tx VALUES (1, 'gamma') ON CONFLICT (id) DO UPDATE SET title = excluded.title", vec![]).unwrap();
            cassie.execute_sql(&session, "COMMIT", vec![]).unwrap();
            let committed = cassie.execute_sql(&session, "SELECT title FROM upsert_tx", vec![]).unwrap();

            // Assert
            assert_eq!(during.rows(), vec![vec![Value::String("beta".into())]]);
            assert_eq!(rolled_back.rows(), vec![vec![Value::String("alpha".into())]]);
            assert_eq!(committed.rows(), vec![vec![Value::String("gamma".into())]]);
            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_reject_upsert_update_of_referenced_key() {
    // Arrange
    let path = data_dir("foreign-key-restrict");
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
                    "CREATE TABLE upsert_restrict_parents (id INT PRIMARY KEY, title TEXT)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "CREATE TABLE upsert_restrict_children (parent_id INT REFERENCES upsert_restrict_parents(id), title TEXT)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "INSERT INTO upsert_restrict_parents VALUES (1, 'alpha')",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "INSERT INTO upsert_restrict_children VALUES (1, 'child')",
                    vec![],
                )
                .unwrap();

            // Act
            let result = cassie.execute_sql(
                &session,
                "INSERT INTO upsert_restrict_parents VALUES (1, 'alpha') ON CONFLICT (id) DO UPDATE SET id = 2",
                vec![],
            );
            let parents = cassie
                .execute_sql(
                    &session,
                    "SELECT title FROM upsert_restrict_parents",
                    vec![],
                )
                .unwrap();

            // Assert
            assert!(result
                .expect_err("referenced key update must be rejected")
                .to_string()
                .contains("still references"));
            assert_eq!(
                parents.rows(),
                vec![vec![Value::String("alpha".to_string())]]
            );

            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_cascade_upsert_update_of_referenced_key() {
    // Arrange
    let path = data_dir("foreign-key-cascade");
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
                    "CREATE TABLE upsert_cascade_parents (id INT PRIMARY KEY, title TEXT)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "CREATE TABLE upsert_cascade_children (parent_id INT, title TEXT, CONSTRAINT upsert_cascade_children_fkey FOREIGN KEY (parent_id) REFERENCES upsert_cascade_parents(id) ON UPDATE CASCADE)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "INSERT INTO upsert_cascade_parents VALUES (1, 'alpha')",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &session,
                    "INSERT INTO upsert_cascade_children VALUES (1, 'child')",
                    vec![],
                )
                .unwrap();

            // Act
            cassie
                .execute_sql(
                    &session,
                    "INSERT INTO upsert_cascade_parents VALUES (1, 'alpha') ON CONFLICT (id) DO UPDATE SET id = 2",
                    vec![],
                )
                .unwrap();
            let children = cassie
                .execute_sql(
                    &session,
                    "SELECT parent_id FROM upsert_cascade_children",
                    vec![],
                )
                .unwrap();

            // Assert
            assert_eq!(children.rows(), vec![vec![Value::Int64(2)]]);

            let _ = std::fs::remove_dir_all(path);
        });
}

#[test]
fn should_reject_transaction_conflict_resolution_of_referenced_key() {
    // Arrange
    let path = data_dir("foreign-key-transaction-conflict");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
            let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
            cassie.startup().unwrap();
            let transaction_session = cassie.create_session("transaction", None);
            let concurrent_session = cassie.create_session("concurrent", None);
            cassie
                .execute_sql(
                    &transaction_session,
                    "CREATE TABLE upsert_tx_fk_parents (id INT PRIMARY KEY, title TEXT)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &transaction_session,
                    "CREATE TABLE upsert_tx_fk_children (parent_id INT REFERENCES upsert_tx_fk_parents(id), title TEXT)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &transaction_session,
                    // A writer of an indexed key does not wait for another one.
                    "CREATE UNIQUE INDEX upsert_tx_fk_titles ON upsert_tx_fk_parents (title)",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(&transaction_session, "BEGIN", vec![])
                .unwrap();
            cassie
                .execute_sql(
                    &transaction_session,
                    "INSERT INTO upsert_tx_fk_parents VALUES (3, 'same') ON CONFLICT (title) DO UPDATE SET id = 2",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &concurrent_session,
                    "INSERT INTO upsert_tx_fk_parents VALUES (1, 'same')",
                    vec![],
                )
                .unwrap();
            cassie
                .execute_sql(
                    &concurrent_session,
                    "INSERT INTO upsert_tx_fk_children VALUES (1, 'child')",
                    vec![],
                )
                .unwrap();

            // Act
            let commit = cassie.execute_sql(&transaction_session, "COMMIT", vec![]);
            let parents = cassie
                .execute_sql(
                    &concurrent_session,
                    "SELECT id FROM upsert_tx_fk_parents",
                    vec![],
                )
                .unwrap();
            let children = cassie
                .execute_sql(
                    &concurrent_session,
                    "SELECT parent_id FROM upsert_tx_fk_children",
                    vec![],
                )
                .unwrap();

            // Assert
            assert!(commit
                .expect_err("commit-time upsert must preserve referential integrity")
                .to_string()
                .contains("still references"));
            assert_eq!(
                parents.rows(),
                vec![vec![Value::Int64(1)]]
            );
            assert_eq!(children.rows(), vec![vec![Value::Int64(1)]]);

            let _ = std::fs::remove_dir_all(path);
        });
}
