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
