use super::*;

#[test]
fn should_decode_default_text_copy_newline_escape() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_newline_escape").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_newline_escape (payload TEXT)")
            .await
            .expect("create table for default-text COPY newline escape");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_newline_escape FROM STDIN",
            b"line\\nbreak\n",
        )
        .await;
        let rows = if response_tag == b'G' {
            client
                .query("SELECT payload FROM compat_copy_text_newline_escape", &[])
                .await
                .expect("read value imported by default-text COPY")
        } else {
            Vec::new()
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "default-text COPY should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(command.as_deref(), Some("COPY 1"));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get::<_, Option<String>>(0),
            Some("line\nbreak".to_string())
        );
    });
}

#[test]
fn should_preserve_escaped_default_text_null_marker_as_text() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_null_escape").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_null_escape (payload TEXT)")
            .await
            .expect("create table for default-text COPY null marker");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_null_escape FROM STDIN",
            b"\\\\N\n\\N\n",
        )
        .await;
        let rows = if response_tag == b'G' {
            client
                .query("SELECT payload FROM compat_copy_text_null_escape", &[])
                .await
                .expect("read values imported by default-text COPY")
        } else {
            Vec::new()
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "default-text COPY should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(command.as_deref(), Some("COPY 2"));
        assert_eq!(rows.len(), 2);
        let mut values = rows
            .iter()
            .map(|row| row.get::<_, Option<String>>(0))
            .collect::<Vec<_>>();
        values.sort();
        assert_eq!(values, vec![None, Some("\\N".to_string())]);
    });
}

#[test]
fn should_decode_default_text_copy_escaped_tab() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_escaped_tab").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_tab (payload TEXT)")
            .await
            .expect("create table for a default-text COPY tab escape");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_tab FROM STDIN",
            b"line\\tdetail\n",
        )
        .await;
        let rows = if response_tag == b'G' {
            client
                .query("SELECT payload FROM compat_copy_text_tab", &[])
                .await
                .expect("read values imported by default-text COPY")
        } else {
            Vec::new()
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "default-text COPY should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(error_code, None);
        assert_eq!(command.as_deref(), Some("COPY 1"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "line\tdetail");
    });
}

#[test]
fn should_import_standalone_backslash_dot_as_a_csv_field() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_csv_backslash_dot").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_csv_backslash_dot (payload TEXT)")
            .await
            .expect("create table for a standalone CSV backslash-dot field");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_csv_backslash_dot FROM STDIN WITH (FORMAT csv)",
            b"before\n\\.\nafter\n",
        )
        .await;
        let mut values = if response_tag == b'G' {
            client
                .query("SELECT payload FROM compat_copy_csv_backslash_dot", &[])
                .await
                .expect("read CSV values after COPY")
                .iter()
                .map(|row| row.get::<_, String>(0))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        values.sort();

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "CSV COPY should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(error_code, None);
        assert_eq!(command.as_deref(), Some("COPY 3"));
        assert_eq!(
            values,
            vec!["\\.".to_string(), "after".to_string(), "before".to_string()]
        );
    });
}

#[test]
fn should_import_escaped_tab_row_before_end_marker() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_escaped_delimiter_eof").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_eof (a TEXT, b TEXT)")
            .await
            .expect("create table for escaped-delimiter COPY");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_eof FROM STDIN",
            b"x\\\ty\tz\n\\.\nignored\trow\n",
        )
        .await;
        let rows = if response_tag == b'G' {
            client
                .query("SELECT a, b FROM compat_copy_text_eof", &[])
                .await
                .expect("read values imported by text COPY")
        } else {
            Vec::new()
        };

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "text COPY should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(error_code, None);
        assert_eq!(command.as_deref(), Some("COPY 1"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "x\ty");
        assert_eq!(rows[0].get::<_, String>(1), "z");
    });
}

#[test]
fn should_reject_mixed_text_copy_record_endings_before_applying_rows() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_record_endings").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE copy_record_endings (payload TEXT)")
            .await
            .expect("create text COPY target");
        let cases: [(&[u8], Option<&str>, &[&str]); 4] = [
            (b"a\nb\r\n", Some("22P04"), &[]),
            (b"a\r\nb\n", Some("22P04"), &[]),
            (b"a\nb\n", None, &["a", "b"]),
            (b"a\r\nb\r\n", None, &["a", "b"]),
        ];

        for (payload, expected_error, expected_values) in cases {
            // Act
            let (response_tag, _, error, command) =
                copy_from_stdin(&server, "COPY copy_record_endings FROM STDIN", payload).await;
            let values: Vec<String> = client
                .query(
                    "SELECT payload FROM copy_record_endings ORDER BY payload",
                    &[],
                )
                .await
                .expect("read persisted text COPY rows")
                .iter()
                .map(|row| row.get(0))
                .collect();

            // Assert
            assert_eq!(response_tag, b'G', "{payload:?}");
            assert_eq!(error.as_deref(), expected_error, "{payload:?}");
            assert_eq!(
                command.as_deref(),
                expected_error.is_none().then_some("COPY 2")
            );
            assert_eq!(values, expected_values, "{payload:?}");
            client
                .batch_execute("DELETE FROM copy_record_endings")
                .await
                .expect("clear target for the next case");
        }
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_validate_text_copy_encoding_only_through_the_end_marker() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_encoding_marker").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE copy_encoding_marker (payload TEXT)")
            .await
            .expect("create text COPY target");
        let cases: [(&[u8], Option<&str>, &[&str]); 3] = [
            (b"good\n\xff\n\\.\n", Some("22021"), &[]),
            (b"good\n\\.\n\xff\n", None, &["good"]),
            (b"good\n\\.\nignored\tfield\n", None, &["good"]),
        ];

        let statements = [
            "COPY copy_encoding_marker FROM STDIN",
            "COPY copy_encoding_marker FROM STDIN WITH (FORMAT TEXT, ENCODING 'UTF8')",
        ];

        for (sql, (payload, expected_error, expected_values)) in statements
            .into_iter()
            .flat_map(|sql| cases.into_iter().map(move |case| (sql, case)))
        {
            // Act
            let (response_tag, _, error, command) = copy_from_stdin(&server, sql, payload).await;
            let values: Vec<String> = client
                .query(
                    "SELECT payload FROM copy_encoding_marker ORDER BY payload",
                    &[],
                )
                .await
                .expect("read persisted text COPY rows")
                .iter()
                .map(|row| row.get(0))
                .collect();

            // Assert
            assert_eq!(response_tag, b'G', "{sql}: {payload:?}");
            assert_eq!(error.as_deref(), expected_error, "{sql}: {payload:?}");
            assert_eq!(
                command.as_deref(),
                expected_error.is_none().then_some("COPY 1"),
                "{sql}: {payload:?}"
            );
            assert_eq!(values, expected_values, "{sql}: {payload:?}");
            client
                .batch_execute("DELETE FROM copy_encoding_marker")
                .await
                .expect("clear target for the next case");
        }
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_skip_the_first_line_of_text_copy_with_header() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_header_skip").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_header (id INT, label TEXT)")
            .await
            .expect("create table for text COPY with HEADER");

        // Act
        let (response_tag, response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_header FROM STDIN WITH (FORMAT text, HEADER true)",
            b"id\tlabel\n1\talpha\n",
        )
        .await;
        let rows = client
            .query("SELECT id, label FROM compat_copy_text_header", &[])
            .await
            .expect("read rows imported by text COPY with HEADER");

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(
            response_tag, b'G',
            "text COPY with HEADER should enter COPY IN; response: {response_payload:?}; \
             SQLSTATE: {error_code:?}"
        );
        assert_eq!(error_code, None);
        assert_eq!(command.as_deref(), Some("COPY 1"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, i32>(0), 1);
    });
}

#[test]
fn should_reject_text_copy_header_match_with_wrong_field_count() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_header_match").await;
        let (client, connection) = server.connect().await;
        client
            .batch_execute("CREATE TABLE compat_copy_text_header_match (id INT, label TEXT)")
            .await
            .expect("create table for text COPY with HEADER MATCH");

        // Act
        let (response_tag, _response_payload, error_code, command) = copy_from_stdin(
            &server,
            "COPY compat_copy_text_header_match FROM STDIN WITH (FORMAT text, HEADER match)",
            b"id\n1\talpha\n",
        )
        .await;

        // Assert
        drop(client);
        server.shutdown(connection).await;
        assert_eq!(response_tag, b'G');
        assert_eq!(error_code.as_deref(), Some("22P04"));
        assert_eq!(command, None);
    });
}

const ENUM_COPY_SETUP: &str =
    "CREATE TYPE copy_restore_level AS ENUM ('low', 'high', 'Mixed label'); \
    CREATE TABLE copy_restore_enum (id INT PRIMARY KEY, label copy_restore_level)";

/// Refs #2546.
#[test]
fn should_restore_nullable_scalar_enum_column_via_text_copy() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_enum_labels").await;
        let (client, connection) = server.connect().await;
        client.batch_execute(ENUM_COPY_SETUP).await.unwrap();
        let oid: i64 = client
            .query_one(
                "SELECT oid::bigint FROM pg_type WHERE typname = 'copy_restore_level'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let socket = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        let (mut reader, mut writer) = socket.into_split();
        support_pgwire::complete_startup(&mut reader, &mut writer).await;

        // Act
        let (tag, _, error, command) = copy_from_stdin(
            &server,
            "COPY copy_restore_enum (id, label) FROM STDIN",
            b"1\tlow\n2\tMixed label\n3\t\\N\n",
        )
        .await;
        support_pgwire::write_frames(
            &mut writer,
            vec![support_pgwire::simple_query_frame(
                "SELECT id, label FROM copy_restore_enum ORDER BY id",
            )],
        )
        .await;
        let frames =
            support_pgwire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5))
                .await;
        drop((reader, writer, client));
        server.shutdown(connection).await;

        // Assert
        assert_eq!(tag, b'G');
        assert_eq!(error, None);
        assert_eq!(command.as_deref(), Some("COPY 3"));
        assert_eq!(support_pgwire::error_code(&frames), None);
        let description = frames
            .iter()
            .find(|(tag, _)| *tag == b'T')
            .expect("enum query RowDescription");
        let fields = support_pgwire::parse_row_description(&description.1);
        assert_eq!(i64::from(fields[1].type_oid), oid);
        assert_eq!(
            support_pgwire::data_rows(&frames),
            [
                vec![Some("1".to_owned()), Some("low".to_owned())],
                vec![Some("2".to_owned()), Some("Mixed label".to_owned())],
                vec![Some("3".to_owned()), None],
            ]
        );
    });
}

/// Refs #2546.
#[test]
fn should_roll_back_text_copy_when_a_later_enum_label_is_invalid() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_enum_invalid").await;
        let (client, connection) = server.connect().await;
        client.batch_execute(ENUM_COPY_SETUP).await.unwrap();
        client
            .batch_execute("INSERT INTO copy_restore_enum VALUES (1, 'low')")
            .await
            .unwrap();

        // Act
        let (tag, _, error, command) = copy_from_stdin(
            &server,
            "COPY copy_restore_enum (id, label) FROM STDIN WITH (FORMAT text)",
            b"2\thigh\n3\tHIGH\n",
        )
        .await;
        let row = client
            .query_one("SELECT id, label::text FROM copy_restore_enum", &[])
            .await
            .expect("only the original row should survive the failed COPY");
        drop(client);
        server.shutdown(connection).await;

        // Assert
        assert_eq!(tag, b'G');
        assert_eq!(error.as_deref(), Some("22P02"));
        assert_eq!(command, None);
        assert_eq!(row.get::<_, i32>(0), 1);
        assert_eq!(row.get::<_, &str>(1), "low");
    });
}

/// Refs #2546.
#[test]
fn should_reject_a_new_label_added_to_an_existing_enum_in_the_copy_transaction() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_uncommitted_enum").await;
        let (client, connection) = server.connect().await;
        client.batch_execute(ENUM_COPY_SETUP).await.unwrap();
        let socket = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        let (mut reader, mut writer) = socket.into_split();
        support_pgwire::complete_startup(&mut reader, &mut writer).await;
        support_pgwire::transaction_control(&mut reader, &mut writer, "BEGIN").await;
        support_pgwire::transaction_control(
            &mut reader,
            &mut writer,
            "ALTER TYPE copy_restore_level ADD VALUE 'new'",
        )
        .await;
        support_pgwire::write_frames(
            &mut writer,
            vec![support_pgwire::simple_query_frame(
                "COPY copy_restore_enum (id, label) FROM STDIN",
            )],
        )
        .await;
        assert_eq!(support_pgwire::read_wire_frame(&mut reader).await.0, b'G');

        // Act
        support_pgwire::write_frames(
            &mut writer,
            vec![
                support_pgwire::copy_data_frame(b"1\tnew\n"),
                support_pgwire::copy_done_frame(),
            ],
        )
        .await;
        let frames =
            support_pgwire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5))
                .await;
        support_pgwire::write_frames(
            &mut writer,
            vec![support_pgwire::simple_query_frame("ROLLBACK")],
        )
        .await;
        let rollback =
            support_pgwire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5))
                .await;
        let count: i64 = client
            .query_one("SELECT count(*) FROM copy_restore_enum", &[])
            .await
            .unwrap()
            .get(0);
        drop((reader, writer, client));
        server.shutdown(connection).await;

        // Assert
        assert_eq!(
            support_pgwire::error_code(&frames).as_deref(),
            Some("55P04")
        );
        assert_eq!(frames.last(), Some(&(b'Z', vec![b'E'])));
        assert_eq!(support_pgwire::error_code(&rollback), None);
        assert_eq!(rollback.last(), Some(&(b'Z', vec![b'I'])));
        assert_eq!(count, 0);
    });
}

/// Refs #2546.
#[test]
fn should_limit_scalar_enum_restore_to_unfiltered_text_copy() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("copy_text_enum_scope").await;
        let (client, connection) = server.connect().await;
        client.batch_execute(ENUM_COPY_SETUP).await.unwrap();

        // Act
        let (where_tag, _, where_error, where_command) = copy_from_stdin(
            &server,
            "COPY copy_restore_enum FROM STDIN WHERE (label > 'high')",
            b"1\tlow\n",
        )
        .await;
        let (csv_tag, _, csv_error, csv_command) = copy_from_stdin(
            &server,
            "COPY copy_restore_enum FROM STDIN WITH (FORMAT csv)",
            b"2,low\n",
        )
        .await;
        let count: i64 = client
            .query_one("SELECT count(*) FROM copy_restore_enum", &[])
            .await
            .unwrap()
            .get(0);
        drop(client);
        server.shutdown(connection).await;

        // Assert
        assert_eq!(where_tag, b'G');
        assert_eq!(where_error.as_deref(), Some("0A000"));
        assert_eq!(where_command, None);
        assert_eq!(csv_tag, b'G');
        assert_eq!(csv_error.as_deref(), Some("0A000"));
        assert_eq!(csv_command, None);
        assert_eq!(count, 0);
    });
}
