use super::*;

/// The rows that `sql` returns, as the server writes them.
async fn text_rows(client: &tokio_postgres::Client, sql: &str) -> Vec<String> {
    match client.simple_query(sql).await {
        Ok(messages) => messages
            .iter()
            .filter_map(|message| match message {
                tokio_postgres::SimpleQueryMessage::Row(row) => Some(
                    (0..row.len())
                        .map(|index| row.get(index).unwrap_or("NULL"))
                        .collect::<Vec<_>>()
                        .join("|"),
                ),
                _ => None,
            })
            .collect(),
        Err(error) => vec![error.to_string()],
    }
}

#[test]
fn should_create_table_as_an_existing_table_with_column_names() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_as_table_column_names").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_table_source (id INT, label TEXT NOT NULL)",
                "INSERT INTO compat_ctas_table_source VALUES (1, 'one'), (2, 'two')",
            ],
        )
        .await
        .expect("create and seed a CTAS table source");

        // Act
        let created = client
            .batch_execute(
                "CREATE TABLE compat_ctas_table_copy (copy_id, copy_label) \
                 AS TABLE compat_ctas_table_source",
            )
            .await;
        // Cassie exposes the implicit row id in `*`; project only the CTAS columns under test.
        let copied_rows = if created.is_ok() {
            Some(
                client
                    .query(
                        "SELECT copy_id, copy_label FROM compat_ctas_table_copy ORDER BY copy_id",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(
            created.is_ok(),
            "CREATE TABLE AS TABLE with an explicit column-name list should succeed: {created:?}"
        );
        let copied_rows = copied_rows
            .expect("successful CTAS should be queryable")
            .expect("read copied table rows");
        assert_eq!(copied_rows.len(), 2);
        assert_eq!(copied_rows[0].columns()[0].name(), "copy_id");
        assert_eq!(copied_rows[0].columns()[0].type_().oid(), 23);
        assert_eq!(copied_rows[0].columns()[1].name(), "copy_label");
        assert_eq!(copied_rows[0].columns()[1].type_().oid(), 25);
        assert_eq!(copied_rows[0].get::<_, i32>(0), 1);
        assert_eq!(copied_rows[0].get::<_, String>(1), "one");
        assert_eq!(copied_rows[1].get::<_, i32>(0), 2);
        assert_eq!(copied_rows[1].get::<_, String>(1), "two");
    });
}

#[test]
fn should_reject_create_table_as_when_column_names_do_not_match_query_width() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_column_name_width").await;
        let (client, connection) = server.connect().await;

        // Act
        let rejected = client
            .batch_execute(
                "CREATE TABLE compat_ctas_wrong_width (first_name, second_name, third_name) AS \
                 SELECT 1 AS first_value, 2 AS second_value",
            )
            .await
            .expect_err("the output name list must match the query width");
        let relation_exists: bool = client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
                 WHERE table_schema = 'public' \
                   AND table_name = 'compat_ctas_wrong_width')",
                &[],
            )
            .await
            .expect("inspect target after rejecting its column list")
            .get(0);

        // Assert
        let sqlstate = db_error(&rejected).code().code().to_owned();
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(sqlstate, "42601");
        assert!(!relation_exists);
    });
}

#[test]
fn should_roll_back_ctas_table_when_query_materialization_fails() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_materialization_rollback").await;
        let (client, connection) = server.connect().await;

        // Act
        let failed = client
            .batch_execute("CREATE TABLE compat_ctas_failed_result AS SELECT 1 / 0 AS value")
            .await;
        let catalog_count = client
            .query_one(
                "SELECT count(*) FROM pg_class \
                 WHERE relname = 'compat_ctas_failed_result'",
                &[],
            )
            .await
            .expect("check catalog after failed CTAS");

        // Assert
        let sqlstate = failed
            .as_ref()
            .err()
            .map(|error| db_error(error).code().code());
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(sqlstate, Some("22012"));
        assert_eq!(catalog_count.get::<_, i64>(0), 0);
    });
}

#[test]
fn should_rollback_explicit_transaction_ctas_for_all_sessions() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_explicit_transaction_rollback").await;
        let (owner, owner_connection) = server.connect().await;
        let (observer, observer_connection) = server.connect().await;

        // Act
        let began = owner.batch_execute("BEGIN").await;
        began.as_ref().expect("BEGIN should succeed");
        let created = owner
            .batch_execute(
                "CREATE TABLE compat_ctas_transactional_result AS \
                 VALUES (1, 'one'), (2, 'two')",
            )
            .await;
        let owner_rows = if created.is_ok() {
            Some(
                owner
                    .query(
                        "SELECT column1, column2 FROM compat_ctas_transactional_result \
                         ORDER BY column1",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let observer_before_rollback = if created.is_ok() {
            Some(
                observer
                    .query_one(
                        "SELECT count(*) FROM pg_class \
                         WHERE relname = 'compat_ctas_transactional_result'",
                        &[],
                    )
                    .await,
            )
        } else {
            None
        };
        let rolled_back = owner.batch_execute("ROLLBACK").await;
        let observer_after_rollback = observer
            .query_one(
                "SELECT count(*) FROM pg_class \
                 WHERE relname = 'compat_ctas_transactional_result'",
                &[],
            )
            .await;

        // Assert
        drop(owner);
        drop(observer);
        observer_connection.abort();
        server.shutdown(owner_connection).await;
        assert!(began.is_ok(), "BEGIN should succeed: {began:?}");
        assert!(created.is_ok(), "CTAS should succeed: {created:?}");
        let owner_rows = owner_rows
            .expect("read-your-writes should follow successful CTAS")
            .expect("read CTAS rows in the owning transaction");
        assert_eq!(owner_rows.len(), 2);
        assert_eq!(owner_rows[0].get::<_, i32>(0), 1);
        assert_eq!(owner_rows[1].get::<_, i32>(0), 2);
        let observer_before_rollback = observer_before_rollback
            .expect("observer inspection should follow successful CTAS")
            .expect("inspect catalog from another session before rollback");
        assert_eq!(observer_before_rollback.get::<_, i64>(0), 0);
        assert!(
            rolled_back.is_ok(),
            "ROLLBACK should succeed: {rolled_back:?}"
        );
        let observer_after_rollback =
            observer_after_rollback.expect("inspect catalog after rollback");
        assert_eq!(observer_after_rollback.get::<_, i64>(0), 0);
    });
}

#[test]
fn should_reject_unsupported_ctas_access_methods_without_creating_a_table() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_unsupported_access_method").await;
        let (client, connection) = server.connect().await;

        // Act
        let rejected = client
            .batch_execute("CREATE TABLE compat_ctas_brin USING brin AS VALUES (1)")
            .await;
        let relation_count = client
            .query_one(
                "SELECT count(*) FROM pg_class WHERE relname = 'compat_ctas_brin'",
                &[],
            )
            .await
            .expect("inspect target after rejecting unsupported CTAS access method");

        // Assert
        let sqlstate = rejected
            .as_ref()
            .err()
            .map(|error| db_error(error).code().code());
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(sqlstate, Some("0A000"));
        assert_eq!(relation_count.get::<_, i64>(0), 0);
    });
}

#[test]
fn should_create_table_as_from_a_with_query() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_with_query").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_with_source (k INT PRIMARY KEY)",
                "INSERT INTO compat_ctas_with_source VALUES (1), (2)",
            ],
        )
        .await
        .expect("create and seed a CTAS source");

        // Act
        let created = execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_with AS \
                 WITH c AS (SELECT k FROM compat_ctas_with_source) SELECT k FROM c",
                "CREATE TABLE IF NOT EXISTS compat_ctas_with AS \
                 WITH c AS (SELECT k FROM compat_ctas_with_source) SELECT k FROM c",
                "CREATE TABLE compat_ctas_recursive (x) AS \
                 WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 4) \
                 SELECT n FROM c",
                "CREATE TABLE compat_ctas_with_empty AS \
                 WITH c AS (SELECT k FROM compat_ctas_with_source) SELECT k FROM c \
                 WITH NO DATA",
            ],
        )
        .await;
        let copied = text_rows(&client, "SELECT k FROM compat_ctas_with ORDER BY k").await;
        let recursive = text_rows(&client, "SELECT x FROM compat_ctas_recursive ORDER BY x").await;
        let empty = text_rows(&client, "SELECT count(*) FROM compat_ctas_with_empty").await;

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(copied, ["1", "2"]);
        assert_eq!(recursive, ["1", "2", "3", "4"]);
        assert_eq!(empty, ["0"]);
    });
}

#[test]
fn should_create_table_as_from_a_parenthesized_query() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_parenthesized_query").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_paren_source (k INT PRIMARY KEY)",
                "INSERT INTO compat_ctas_paren_source VALUES (1), (2)",
            ],
        )
        .await
        .expect("create and seed a CTAS source");

        // Act
        let created = execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_paren AS (SELECT k FROM compat_ctas_paren_source)",
                "CREATE TABLE compat_ctas_nested AS ((SELECT k FROM compat_ctas_paren_source))",
                "CREATE TABLE compat_ctas_union AS \
                 (SELECT k FROM compat_ctas_paren_source) UNION ALL \
                 (SELECT k + 10 FROM compat_ctas_paren_source) WITH DATA",
                "CREATE TABLE compat_ctas_paren_with (b) AS \
                 (WITH c AS (SELECT k FROM compat_ctas_paren_source) SELECT * FROM c)",
                "CREATE TABLE compat_ctas_nested_with AS \
                 ((WITH c AS (SELECT k FROM compat_ctas_paren_source) SELECT k FROM c))",
            ],
        )
        .await;
        let single = text_rows(&client, "SELECT k FROM compat_ctas_paren ORDER BY k").await;
        let nested = text_rows(&client, "SELECT k FROM compat_ctas_nested ORDER BY k").await;
        let union = text_rows(&client, "SELECT count(*), sum(k) FROM compat_ctas_union").await;
        let with = text_rows(&client, "SELECT b FROM compat_ctas_paren_with ORDER BY b").await;
        let nested_with =
            text_rows(&client, "SELECT k FROM compat_ctas_nested_with ORDER BY k").await;
        let derived = text_rows(
            &client,
            "SELECT k FROM \
             ((WITH c AS (SELECT k FROM compat_ctas_paren_source) SELECT k FROM c)) t \
             ORDER BY k",
        )
        .await;
        let alone = text_rows(&client, "(WITH c AS (SELECT 7 AS n) SELECT n FROM c)").await;

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(single, ["1", "2"]);
        assert_eq!(nested, ["1", "2"]);
        assert_eq!(union, ["4|26"]);
        assert_eq!(with, ["1", "2"]);
        assert_eq!(nested_with, ["1", "2"]);
        assert_eq!(derived, ["1", "2"]);
        assert_eq!(alone, ["7"]);
    });
}

#[test]
fn should_report_the_query_error_of_create_table_as() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_query_error").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &["CREATE TABLE compat_ctas_error_source (k INT PRIMARY KEY)"],
        )
        .await
        .expect("create a CTAS source");

        // Act
        let mut failures = Vec::new();
        for query in [
            "WITH c AS (SELECT k FROM compat_ctas_error_source) SELECT missing FROM c",
            "(SELECT missing FROM compat_ctas_error_source)",
        ] {
            let failed = client
                .batch_execute(&format!("CREATE TABLE compat_ctas_error AS {query}"))
                .await
                .expect_err("the query names a column that does not exist");
            let error = db_error(&failed);
            failures.push((error.code().code().to_owned(), error.message().to_owned()));
        }

        // Assert
        drop(client);
        server.shutdown(connection).await;
        for (sqlstate, message) in failures {
            assert_eq!(sqlstate, "42703", "{message}");
            assert!(message.contains("missing"), "{message}");
            assert!(!message.contains("INSERT"), "{message}");
        }
    });
}

#[test]
fn should_name_the_first_columns_of_create_table_as() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("ctas_fewer_names").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_fewer_source (id INT PRIMARY KEY, v INT)",
                "INSERT INTO compat_ctas_fewer_source VALUES (1, 10)",
                "CREATE TABLE compat_ctas_keyless_source (w INT, v INT)",
                "INSERT INTO compat_ctas_keyless_source VALUES (2, 20)",
            ],
        )
        .await
        .expect("create and seed CTAS sources");

        // Act
        let created = execute_statements(
            &client,
            &[
                "CREATE TABLE compat_ctas_fewer (a) AS \
                 SELECT id, v FROM compat_ctas_fewer_source",
                "CREATE TABLE compat_ctas_keyless (a) AS \
                 SELECT * FROM compat_ctas_keyless_source",
            ],
        )
        .await;
        let declared = text_rows(&client, "SELECT a, v FROM compat_ctas_fewer").await;
        let keyless = text_rows(&client, "SELECT a, v FROM compat_ctas_keyless").await;
        let repeated = client
            .batch_execute(
                "CREATE TABLE compat_ctas_repeated (v) AS \
                 SELECT id, v FROM compat_ctas_fewer_source",
            )
            .await
            .map_err(|error| db_error(&error).code().code().to_owned());

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(declared, ["1|10"]);
        assert_eq!(keyless, ["2|20"]);
        assert_eq!(repeated, Err("42701".to_owned()));
    });
}

#[test]
fn should_name_the_first_columns_of_a_materialized_view() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("materialized_view_fewer_names").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_mv_fewer_source (id INT PRIMARY KEY, v INT)",
                "INSERT INTO compat_mv_fewer_source VALUES (1, 10)",
                "CREATE TABLE compat_mv_keyless_source (w INT, v INT)",
                "INSERT INTO compat_mv_keyless_source VALUES (2, 20)",
            ],
        )
        .await
        .expect("create and seed view sources");

        // Act
        let created = execute_statements(
            &client,
            &[
                "CREATE MATERIALIZED VIEW compat_mv_fewer (a) AS \
                 SELECT id, v FROM compat_mv_fewer_source",
                "CREATE MATERIALIZED VIEW compat_mv_keyless (a) AS \
                 SELECT * FROM compat_mv_keyless_source",
                "REFRESH MATERIALIZED VIEW compat_mv_fewer",
            ],
        )
        .await;
        let declared = text_rows(&client, "SELECT a, v FROM compat_mv_fewer").await;
        let keyless = text_rows(&client, "SELECT a, v FROM compat_mv_keyless").await;
        let too_many = client
            .batch_execute(
                "CREATE MATERIALIZED VIEW compat_mv_too_many (a, b, c) AS \
                 SELECT * FROM compat_mv_keyless_source",
            )
            .await
            .map_err(|error| db_error(&error).code().code().to_owned());

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(declared, ["1|10"]);
        assert_eq!(keyless, ["2|20"]);
        assert_eq!(too_many, Err("42601".to_owned()));
    });
}
