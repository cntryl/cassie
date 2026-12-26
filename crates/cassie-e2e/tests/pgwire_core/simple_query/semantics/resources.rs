use super::*;
#[test]
fn should_encode_table_csv_delimiter_null_force_quote_options() {
    // Arrange
    let path = data_dir("copy-table-csv-out");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("Cassie");
    cassie.startup().expect("startup");
    seed_copy_export_rows(&cassie);

    runtime().block_on(async {
        let (addr, server) = spawn_pgwire_server(&cassie).await;
        let mut socket = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect pgwire");
        let (read_half, mut write_half) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        start_pgwire_session(&mut reader, &mut write_half).await;

        // Act
        let frames = write_simple_query_and_read_frames(
            &mut reader,
            &mut write_half,
            "COPY pgwire_copy_export_rows (id, title, note) TO STDOUT \
                 WITH (FORMAT CSV, DELIMITER '|', NULL 'missing', FORCE_QUOTE *)",
        )
        .await;

        // Assert
        assert_copy_out_response(&frames, 0, 3);
        assert_eq!(
            copy_out_bytes(&frames),
            b"\"1\"|\"alpha\"|missing\n\"2\"|\"a,comma\"|\"present\"\n"
        );

        drop(socket);
        server.abort();
        let _ = server.await;
    });
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_recover_pgwire_after_oversized_sql_resource_limit() {
    // Arrange
    let path = data_dir("sql-resource-limit");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            ..CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
        cassie.startup().expect("startup");
        let (addr, server) = spawn_pgwire_server_with_config(&cassie, config).await;
        let mut socket = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect pgwire");
        let (read_half, mut write_half) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        start_pgwire_session(&mut reader, &mut write_half).await;

        // Act
        let oversized = "x".repeat(1024 * 1024 + 1);
        let rejected =
            write_simple_query_and_read_frames(&mut reader, &mut write_half, &oversized).await;
        let recovered =
            write_simple_query_and_read_frames(&mut reader, &mut write_half, "SELECT version()")
                .await;

        // Assert
        assert_eq!(rejected[0].0, b'E');
        assert_eq!(
            error_field(&parse_error_fields(&rejected[0].1), 'C'),
            Some("54000")
        );
        assert_eq!(rejected.last().map(|frame| frame.0), Some(b'Z'));
        assert!(recovered.iter().all(|frame| frame.0 != b'E'));
        assert_eq!(recovered.last().map(|frame| frame.0), Some(b'Z'));

        drop(socket);
        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_recover_pgwire_after_an_over_budget_ordered_projection() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        ..CassieRuntimeConfig::default()
    };
    config.limits.query_memory_budget_bytes = 864 * 1024;
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE wire_order_budget (sort_key BIGINT, payload TEXT)",
            vec![],
        )
        .expect("table");
    let collection = canonical_relation_name("postgres", "public", "wire_order_budget");
    for sort_key in 1..=4 {
        cassie
            .ingest_document(
                &collection,
                serde_json::json!({"sort_key": sort_key, "payload": "x".repeat(48 * 1024)}),
            )
            .expect("seed wide row");
    }

    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener(
            listener,
            std::sync::Arc::new(cassie),
            config,
        ));
        let socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        pgwire_support::complete_startup(&mut reader, &mut writer).await;
        let deadline = Duration::from_secs(5);

        // Act
        let oversized = "SELECT payload AS first, payload AS second, payload AS third,                          payload AS fourth FROM wire_order_budget ORDER BY sort_key DESC NULLS LAST";
        pgwire_support::write_frames(&mut writer, vec![simple_query_frame(oversized)]).await;
        let rejected = pgwire_support::read_frames_until_ready_within(&mut reader, deadline).await;
        pgwire_support::write_frames(&mut writer, vec![simple_query_frame("SELECT 42")]).await;
        let recovered = pgwire_support::read_frames_until_ready_within(&mut reader, deadline).await;

        // Assert
        assert_eq!(pgwire_support::error_code(&rejected).as_deref(), Some("54000"));
        assert_eq!(
            pgwire_support::data_rows(&rejected),
            Vec::<Vec<Option<String>>>::new()
        );
        assert!(!rejected.iter().any(|frame| frame.0 == b'C'));
        assert_eq!(rejected.last(), Some(&(b'Z', vec![b'I'])));
        assert_eq!(pgwire_support::error_code(&recovered), None);
        assert_eq!(
            pgwire_support::data_rows(&recovered),
            vec![vec![Some("42".to_owned())]]
        );

        server.abort();
        let _ = server.await;
    });
}

pub(super) const DELETE_QUERY_BUDGET: usize = 256 * 1024;

pub(super) async fn with_delete_query_budget<T>(
    run: impl AsyncFnOnce(tokio_postgres::Client) -> T,
) -> T {
    let config = CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        limits: cassie::config::CassieRuntimeLimits {
            query_memory_budget_bytes: DELETE_QUERY_BUDGET,
            ..cassie::config::CassieRuntimeLimits::default()
        },
        ..CassieRuntimeConfig::default()
    };
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory instance");
    cassie.startup().expect("startup");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let port = listener.local_addr().expect("listener address").port();
    let mut client_config = tokio_postgres::Config::new();
    client_config
        .host("127.0.0.1")
        .port(port)
        .user("root")
        .password(&config.password)
        .dbname("postgres");
    let server = tokio::spawn(cassie::pgwire::server::run_with_listener(
        listener,
        std::sync::Arc::new(cassie),
        config,
    ));
    let (client, connection) = client_config
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connect pgwire");
    let connection = tokio::spawn(connection);
    let result = run(client).await;
    connection.abort();
    server.abort();
    let _ = connection.await;
    let _ = server.await;
    result
}

pub(super) async fn stage_delete_budget_rows(client: &tokio_postgres::Client, table: &str) {
    let payload = "x".repeat(640);
    for first in (0..96).step_by(8) {
        let rows = (first..first + 8)
            .map(|id| format!("({id}, '{payload}')"))
            .collect::<Vec<_>>()
            .join(", ");
        client
            .batch_execute(&format!("INSERT INTO {table} VALUES {rows}"))
            .await
            .expect("stage eight rows");
    }
}

#[test]
fn should_delete_indexed_target_within_budget_given_unrelated_staged_rows() {
    // Arrange
    let deleted = runtime().block_on(with_delete_query_budget(async |client| {
        for sql in [
            "CREATE TABLE delete_staging (id INT, payload TEXT)",
            "CREATE TABLE delete_target (id INT)",
            "CREATE INDEX delete_target_id ON delete_target (id)",
            "INSERT INTO delete_target VALUES (1)",
            "BEGIN",
        ] {
            client
                .batch_execute(sql)
                .await
                .expect("create fixtures and begin");
        }
        stage_delete_budget_rows(&client, "delete_staging").await;
        let probe = client
            .simple_query("SELECT 1")
            .await
            .expect("usable transaction");
        assert!(probe.iter().any(|message| matches!(
            message, tokio_postgres::SimpleQueryMessage::Row(row) if row.get(0) == Some("1")
        )));

        // Act
        let deleted = client
            .simple_query("DELETE FROM delete_target WHERE id = 1 RETURNING id")
            .await;
        client.batch_execute("ROLLBACK").await.expect("rollback");
        deleted
    }));

    // Assert
    let rows = deleted.expect("keyed DELETE fits the query budget");
    assert!(matches!(
        rows.as_slice(),
        [tokio_postgres::SimpleQueryMessage::RowDescription(_),
         tokio_postgres::SimpleQueryMessage::Row(row),
         tokio_postgres::SimpleQueryMessage::CommandComplete(1)] if row.get(0) == Some("1")
    ));
}

#[test]
fn should_reject_delete_given_returned_staged_rows_larger_than_the_query_budget() {
    // Arrange
    let rejected = runtime().block_on(with_delete_query_budget(async |client| {
        for sql in [
            "CREATE TABLE wide_delete_target (id INT, payload TEXT)",
            "CREATE INDEX wide_delete_id ON wide_delete_target (id)",
            "BEGIN",
        ] {
            client
                .batch_execute(sql)
                .await
                .expect("create indexed target and begin");
        }
        stage_delete_budget_rows(&client, "wide_delete_target").await;
        client
            .simple_query("SELECT 1")
            .await
            .expect("usable transaction");

        // Act
        let rejected = client
            .simple_query("DELETE FROM wide_delete_target RETURNING id, payload")
            .await;
        client.batch_execute("ROLLBACK").await.expect("rollback");
        rejected
    }));

    // Assert
    let error = rejected.expect_err("the deleted rows and their returned copies must not fit");
    let message = error.as_db_error().expect("database error").message();
    assert!(
        message.starts_with("query memory budget exceeded: "),
        "{message}"
    );
}

#[test]
fn should_report_partial_explain_actuals_after_a_memory_refusal() {
    // Arrange
    let mut config = CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        ..CassieRuntimeConfig::default()
    };
    config.limits.query_memory_budget_bytes = 256 * 1024;
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE wire_explain_private (id BIGINT, payload TEXT)",
            vec![],
        )
        .expect("table");
    let collection = canonical_relation_name("postgres", "public", "wire_explain_private");
    cassie
        .midge
        .put_documents(
            &collection,
            vec![(
                Some("fixture-row".to_owned()),
                serde_json::json!({"id": 1, "payload": "private_payload".repeat(32 * 1024)}),
            )],
        )
        .expect("seed");

    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener(
            listener,
            std::sync::Arc::new(cassie),
            config,
        ));
        let mut socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect pgwire");
        let (read_half, mut writer) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        start_pgwire_session(&mut reader, &mut writer).await;

        // Act
        let plain = write_simple_query_and_read_frames(
            &mut reader,
            &mut writer,
            "SELECT payload FROM wire_explain_private",
        )
        .await;
        let failed = write_simple_query_and_read_frames(
            &mut reader,
            &mut writer,
            "EXPLAIN ANALYZE SELECT payload FROM wire_explain_private",
        )
        .await;
        let recovered =
            write_simple_query_and_read_frames(&mut reader, &mut writer, "SELECT 42").await;

        // Assert
        let original = parse_error_fields(
            &plain
                .iter()
                .find(|frame| frame.0 == b'E')
                .expect("query refusal")
                .1,
        );
        let error = parse_error_fields(
            &failed
                .iter()
                .find(|frame| frame.0 == b'E')
                .expect("analysis refusal")
                .1,
        );
        assert_eq!(error_field(&error, 'C'), Some("54000"));
        assert!(error_field(&error, 'M')
            .expect("original message")
            .contains("query memory budget exceeded"));
        assert!(error_field(&original, 'D').is_none());
        let detail = error_field(&error, 'D').expect("partial actuals");
        assert!(detail.starts_with("EXPLAIN ANALYZE incomplete"));
        assert!(detail.contains("phase="));
        assert!(detail.contains("requested_total_bytes="));
        assert!(detail.contains("limit_bytes=262144"));
        assert!(detail.len() <= 512);
        assert!(!detail.contains("wire_explain_private"));
        assert!(!detail.contains("private_payload"));
        assert!(!failed.iter().any(|frame| matches!(frame.0, b'D' | b'C')));
        assert_eq!(failed.last(), Some(&(b'Z', vec![b'I'])));
        assert_eq!(
            pgwire_support::data_rows(&recovered),
            vec![vec![Some("42".to_owned())]]
        );

        drop(socket);
        server.abort();
        let _ = server.await;
    });
}
