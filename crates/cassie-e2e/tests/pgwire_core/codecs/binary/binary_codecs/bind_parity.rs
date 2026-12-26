use super::*;
// PostgreSQL 18.6 parity for Bind validation order and binary parameter widths.

pub(super) fn run_bind(
    sql: &str,
    parameter_types: &[i32],
    parameter_formats: &[i16],
    parameters: &[Option<&[u8]>],
    result_formats: &[i16],
) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let (frames, server) = start_extended_query(
            cassie,
            support::parse_frame_with_types("bind_parity_stmt", sql, parameter_types),
            support::bind_frame_with_formats(
                "bind_parity_portal",
                "bind_parity_stmt",
                parameter_formats,
                parameters,
                result_formats,
            ),
            support::execute_frame("bind_parity_portal"),
        )
        .await;
        server.stop().await;
        frames
    })
}

pub(super) fn assert_error(frames: &[WireFrame], sqlstate: &str, message: &str) {
    assert_eq!(
        support::error_code(frames).as_deref(),
        Some(sqlstate),
        "{:?}",
        error_message(frames)
    );
    assert_eq!(error_message(frames).as_deref(), Some(message));
}

#[test]
fn should_accept_result_format_codes_for_statements_that_return_no_rows() {
    // Arrange
    let sql = "SET application_name = 'x'";

    for formats in [&[0_i16, 0][..], &[1_i16][..], &[1_i16, 0, 1][..]] {
        // Act
        let frames = run_bind(sql, &[], &[], &[], formats);

        // Assert
        assert_eq!(support::error_code(&frames), None, "{formats:?}");
        assert!(frames.iter().any(|frame| frame.0 == b'C'));
    }
}

#[test]
fn should_reject_result_format_count_that_does_not_match_returned_columns() {
    // Arrange
    // Act
    let frames = run_bind("SELECT 1, 2", &[], &[], &[], &[0, 0, 0]);

    // Assert
    assert_error(
        &frames,
        "08P01",
        "bind message has 3 result formats but query has 2 columns",
    );
}

#[test]
fn should_check_parameter_count_before_result_formats() {
    // Arrange
    // Act
    let frames = run_bind("SELECT $1::int", &[], &[], &[], &[0, 0]);

    // Assert
    assert_error(
        &frames,
        "08P01",
        "bind message supplies 0 parameters, but prepared statement \"bind_parity_stmt\" requires 1",
    );
}

#[test]
fn should_report_binary_parameter_width_errors_like_postgresql() {
    // Arrange
    const EXCESS: (&str, &str) = ("22P03", "incorrect binary data format in bind parameter 1");
    const SHORT: (&str, &str) = ("08P01", "insufficient data left in message");
    let cases: [(i32, usize, (&str, &str)); 21] = [
        (23, 5, EXCESS),
        (23, 3, SHORT),
        (23, 0, SHORT),
        (21, 3, EXCESS),
        (21, 1, SHORT),
        (20, 9, EXCESS),
        (20, 4, SHORT),
        (700, 5, EXCESS),
        (700, 3, SHORT),
        (701, 9, EXCESS),
        (701, 4, SHORT),
        (16, 2, EXCESS),
        (16, 0, ("08P01", "no data left in message")),
        (2_950, 17, EXCESS),
        (2_950, 15, SHORT),
        (26, 5, EXCESS),
        (26, 3, SHORT),
        (1_082, 5, EXCESS),
        (1_082, 3, SHORT),
        (1_114, 9, EXCESS),
        (1_114, 7, SHORT),
    ];

    for (oid, length, (sqlstate, message)) in cases {
        // Act
        let payload = vec![0_u8; length];
        let frames = run_bind("SELECT $1", &[oid], &[1], &[Some(&payload)], &[0]);

        // Assert
        assert_eq!(
            support::error_code(&frames).as_deref(),
            Some(sqlstate),
            "OID {oid} length {length}: {:?}",
            error_message(&frames)
        );
        assert_eq!(
            error_message(&frames).as_deref(),
            Some(message),
            "OID {oid} length {length}"
        );
    }
}

pub(super) fn run_copy_fail(message: &[u8]) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE copy_fail_parity (value TEXT)",
                Vec::new(),
            )
            .expect("create table");
        let server = support::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        support::complete_startup(&mut reader, &mut writer).await;
        support::write_frames(
            &mut writer,
            vec![support::simple_query_frame(
                "COPY copy_fail_parity (value) FROM STDIN",
            )],
        )
        .await;
        assert_eq!(support::read_wire_frame(&mut reader).await.0, b'G');
        let mut body = message.to_vec();
        body.push(0);
        let mut frame = vec![b'f'];
        frame.extend_from_slice(&i32::try_from(body.len() + 4).expect("length").to_be_bytes());
        frame.extend_from_slice(&body);
        support::write_frames(&mut writer, vec![frame]).await;
        let frames = support::read_frames_until_ready(&mut reader).await;
        server.stop().await;
        frames
    })
}

#[test]
fn should_report_invalid_utf8_copy_fail_message_as_invalid_byte_sequence() {
    // Arrange
    // Act
    let frames = run_copy_fail(b"bad\xff");

    // Assert
    assert_error(
        &frames,
        "22021",
        "invalid byte sequence for encoding \"UTF8\": 0xff",
    );
}

#[test]
fn should_report_valid_copy_fail_message_as_query_canceled() {
    // Arrange
    // Act
    let frames = run_copy_fail(b"plain");

    // Assert
    assert_error(&frames, "57014", "COPY from stdin failed: plain");
}

#[test]
fn should_accept_non_finite_float_array_text_parameters() {
    // Arrange
    let cases: [(i32, &[u8], &str); 3] = [
        (
            1_022,
            b"{NaN,Infinity,-Infinity}",
            "{NaN,Infinity,-Infinity}",
        ),
        (1_021, b"{NaN,-inf}", "{NaN,-Infinity}"),
        (1_022, b"{1.5,NULL}", "{1.5,NULL}"),
    ];

    for (oid, payload, expected) in cases {
        // Act
        let frames = run_bind("SELECT $1", &[oid], &[0], &[Some(payload)], &[0]);

        // Assert
        assert_cell(&frames, expected);
    }
}

#[test]
fn should_accept_non_finite_float_array_sql_literals() {
    // Arrange
    // Act
    let frames = run_no_parameter("SELECT '{NaN,Infinity,-Infinity}'::float8[]");

    // Assert
    assert_cell(&frames, "{NaN,Infinity,-Infinity}");
}
