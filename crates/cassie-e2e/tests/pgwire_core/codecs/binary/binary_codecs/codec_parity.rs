use super::*;
// PostgreSQL 18.6 parity for bind-parameter codecs (raw wire probes).

pub(super) const TEXT_ARRAY_OID: i32 = 1_009;
pub(super) const INT4_ARRAY_OID: i32 = 1_007;

pub(super) fn int4_element(value: i32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub(super) fn binary_array(
    ndim: i32,
    has_null: i32,
    element_oid: i32,
    dimensions: &[(i32, i32)],
    elements: &[Option<Vec<u8>>],
) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in [ndim, has_null, element_oid] {
        bytes.extend_from_slice(&field.to_be_bytes());
    }
    for (length, lower_bound) in dimensions {
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&lower_bound.to_be_bytes());
    }
    for element in elements {
        match element {
            Some(element) => {
                bytes.extend_from_slice(
                    &i32::try_from(element.len()).expect("length").to_be_bytes(),
                );
                bytes.extend_from_slice(element);
            }
            None => bytes.extend_from_slice(&(-1_i32).to_be_bytes()),
        }
    }
    bytes
}

pub(super) fn run_single_parameter(
    sql: &str,
    oid: i32,
    format: i16,
    parameter: &[u8],
) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let (frames, server) = start_extended_query(
            cassie,
            support::parse_frame_with_types("codec_parity_stmt", sql, &[oid]),
            support::bind_frame_with_formats(
                "codec_parity_portal",
                "codec_parity_stmt",
                &[format],
                &[Some(parameter)],
                &[0],
            ),
            support::execute_frame("codec_parity_portal"),
        )
        .await;
        server.stop().await;
        frames
    })
}

pub(super) fn run_no_parameter(sql: &str) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let (frames, server) = start_extended_query(
            cassie,
            support::parse_frame("codec_parity_stmt", sql),
            support::bind_frame_with_formats(
                "codec_parity_portal",
                "codec_parity_stmt",
                &[],
                &[],
                &[0],
            ),
            support::execute_frame("codec_parity_portal"),
        )
        .await;
        server.stop().await;
        frames
    })
}

pub(super) fn first_cell(frames: &[WireFrame]) -> Option<String> {
    support::data_rows(frames)
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next().flatten())
}

pub(super) fn assert_cell(frames: &[WireFrame], expected: &str) {
    assert_eq!(
        support::error_code(frames),
        None,
        "unexpected error for expected cell {expected}"
    );
    assert_eq!(first_cell(frames).as_deref(), Some(expected));
}

pub(super) fn assert_sqlstate(frames: &[WireFrame], expected: &str) {
    assert_eq!(support::error_code(frames).as_deref(), Some(expected));
}

#[test]
fn should_decode_binary_array_with_zero_length_dimension_as_empty() {
    // Arrange
    let parameter = binary_array(1, 0, 23, &[(0, 1)], &[]);

    // Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 1, &parameter);

    // Assert
    assert_cell(&frames, "{}");
}

#[test]
fn should_decode_binary_text_array_with_zero_length_dimension_as_empty() {
    // Arrange
    let parameter = binary_array(1, 0, 25, &[(0, 1)], &[]);

    // Act
    let frames = run_single_parameter("SELECT $1::text[]", TEXT_ARRAY_OID, 1, &parameter);

    // Assert
    assert_cell(&frames, "{}");
}

#[test]
fn should_accept_binary_array_has_null_flag_without_null_elements() {
    // Arrange
    let parameter = binary_array(1, 1, 23, &[(1, 1)], &[Some(int4_element(7))]);

    // Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 1, &parameter);

    // Assert
    assert_cell(&frames, "{7}");
}

#[test]
fn should_accept_binary_array_null_element_when_has_null_flag_is_clear() {
    // Arrange
    let parameter = binary_array(1, 0, 23, &[(2, 1)], &[Some(int4_element(7)), None]);

    // Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 1, &parameter);

    // Assert
    assert_cell(&frames, "{7,NULL}");
}

#[test]
fn should_accept_binary_empty_array_with_has_null_flag_set() {
    // Arrange
    let parameter = binary_array(0, 1, 23, &[], &[]);

    // Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 1, &parameter);

    // Assert
    assert_cell(&frames, "{}");
}

#[test]
fn should_reject_binary_text_parameter_with_nul_byte() {
    // Arrange
    let parameter = [0x61, 0x00, 0x62];

    // Act
    let frames = run_single_parameter("SELECT $1::text", 25, 1, &parameter);

    // Assert
    assert_sqlstate(&frames, "22021");
}

#[test]
fn should_reject_binary_text_parameter_with_invalid_utf8() {
    // Arrange
    let parameter = [0x61, 0xff];

    // Act
    let frames = run_single_parameter("SELECT $1::text", 25, 1, &parameter);

    // Assert
    assert_sqlstate(&frames, "22021");
}

#[test]
fn should_reject_binary_text_array_element_with_nul_byte() {
    // Arrange
    let parameter = binary_array(1, 0, 25, &[(1, 1)], &[Some(vec![0x61, 0x00])]);

    // Act
    let frames = run_single_parameter("SELECT $1::text[]", TEXT_ARRAY_OID, 1, &parameter);

    // Assert
    assert_sqlstate(&frames, "22021");
}

#[test]
fn should_reject_binary_json_parameter_with_nul_byte() {
    // Arrange
    let parameter = b"\"a\x00b\"";

    // Act
    let frames = run_single_parameter("SELECT $1::json", 114, 1, parameter);

    // Assert
    assert_sqlstate(&frames, "22021");
}

#[test]
fn should_reject_binary_jsonb_parameter_with_nul_byte() {
    // Arrange
    let parameter = b"\x01\"a\x00b\"";

    // Act
    let frames = run_single_parameter("SELECT $1::jsonb", 3802, 1, parameter);

    // Assert
    assert_sqlstate(&frames, "22021");
}

#[test]
fn should_not_quote_non_ascii_whitespace_in_text_array_output() {
    // Arrange
    let sql = "SELECT ARRAY[E'a\\u00a0b']::text[]";

    // Act
    let frames = run_no_parameter(sql);

    // Assert
    assert_cell(&frames, "{a\u{a0}b}");
}

#[test]
fn should_quote_ascii_whitespace_in_text_array_output() {
    // Arrange
    let sql = "SELECT ARRAY[E'a b', E'c\\td']::text[]";

    // Act
    let frames = run_no_parameter(sql);

    // Assert
    assert_cell(&frames, "{\"a b\",\"c\td\"}");
}

#[test]
fn should_report_invalid_json_text_parameter_as_invalid_text_representation() {
    // Arrange
    // Act
    let frames = run_single_parameter("SELECT $1::json", 114, 0, b"\x7bbad");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_invalid_jsonb_text_parameter_as_invalid_text_representation() {
    // Arrange
    // Act
    let frames = run_single_parameter("SELECT $1::jsonb", 3802, 0, b"\x7bbad");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_malformed_array_text_parameter_as_invalid_text_representation() {
    // Arrange
    // Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 0, b"\x7b1,");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_invalid_numeric_text_parameter_as_invalid_text_representation() {
    // Arrange
    // Act
    let frames = run_single_parameter("SELECT $1::numeric", 1_700, 0, b"abc");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_reject_uuid_text_parameter_with_surrounding_whitespace() {
    // Arrange
    // Act
    let frames = run_single_parameter(
        "SELECT $1::uuid",
        2_950,
        0,
        b" 550e8400-e29b-41d4-a716-446655440000 ",
    );

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_reject_uuid_text_parameter_with_urn_prefix() {
    // Arrange
    // Act
    let frames = run_single_parameter(
        "SELECT $1::uuid",
        2_950,
        0,
        b"urn:uuid:550e8400-e29b-41d4-a716-446655440000",
    );

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_accept_uuid_text_parameter_with_hyphen_after_any_four_digit_group() {
    // Arrange
    // Act
    let frames = run_single_parameter(
        "SELECT $1::uuid",
        2_950,
        0,
        b"550e-8400-e29b-41d4-a716-4466-5544-0000",
    );

    // Assert
    assert_cell(&frames, "550e8400-e29b-41d4-a716-446655440000");
}

#[test]
fn should_accept_uuid_text_parameter_in_braces() {
    // Arrange
    // Act
    let frames = run_single_parameter(
        "SELECT $1::uuid",
        2_950,
        0,
        b"{550e8400e29b41d4a716446655440000}",
    );

    // Assert
    assert_cell(&frames, "550e8400-e29b-41d4-a716-446655440000");
}

#[test]
fn should_apply_uuid_input_grammar_to_sql_cast_literals() {
    // Arrange
    let accepted = "SELECT '550e-8400-e29b-41d4-a716-4466-5544-0000'::uuid";
    let urn = "SELECT 'urn:uuid:550e8400-e29b-41d4-a716-446655440000'::uuid";
    let spaced = "SELECT ' 550e8400-e29b-41d4-a716-446655440000'::uuid";

    // Act
    let accepted = run_no_parameter(accepted);
    let urn = run_no_parameter(urn);
    let spaced = run_no_parameter(spaced);

    // Assert
    assert_cell(&accepted, "550e8400-e29b-41d4-a716-446655440000");
    assert_sqlstate(&urn, "22P02");
    assert_sqlstate(&spaced, "22P02");
}

pub(super) fn error_message(frames: &[WireFrame]) -> Option<String> {
    frames
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .and_then(|(_, payload)| {
            support::parse_error_fields(payload)
                .into_iter()
                .find(|(kind, _)| *kind == 'M')
                .map(|(_, message)| message)
        })
}

#[test]
fn should_report_out_of_range_text_array_elements_as_numeric_value_out_of_range() {
    // Arrange
    let cases: [(i32, &[u8], &str); 4] = [
        (
            INT4_ARRAY_OID,
            b"{99999999999}",
            "value \"99999999999\" is out of range for type integer",
        ),
        (
            1_005,
            b"{40000}",
            "value \"40000\" is out of range for type smallint",
        ),
        (
            1_016,
            b"{9223372036854775808}",
            "value \"9223372036854775808\" is out of range for type bigint",
        ),
        (
            1_022,
            b"{1e400}",
            "\"1e400\" is out of range for type double precision",
        ),
    ];

    for (oid, payload, message) in cases {
        // Act
        let frames = run_single_parameter("SELECT $1", oid, 0, payload);

        // Assert
        assert_sqlstate(&frames, "22003");
        assert_eq!(error_message(&frames).as_deref(), Some(message));
    }
}

#[test]
fn should_keep_text_array_element_syntax_errors_as_invalid_text_representation() {
    // Arrange
    let cases: [(i32, &[u8], &str); 3] = [
        (
            INT4_ARRAY_OID,
            b"{abc}",
            "invalid input syntax for type integer: \"abc\"",
        ),
        (
            INT4_ARRAY_OID,
            b"{1.5}",
            "invalid input syntax for type integer: \"1.5\"",
        ),
        (
            1_022,
            b"{abc}",
            "invalid input syntax for type double precision: \"abc\"",
        ),
    ];

    for (oid, payload, message) in cases {
        // Act
        let frames = run_single_parameter("SELECT $1", oid, 0, payload);

        // Assert
        assert_sqlstate(&frames, "22P02");
        assert_eq!(error_message(&frames).as_deref(), Some(message));
    }
}

pub(super) fn binary_copy_payload(field: &[u8]) -> Vec<u8> {
    let mut payload = b"PGCOPY\n\xff\r\n\0".to_vec();
    payload.extend_from_slice(&0_i32.to_be_bytes());
    payload.extend_from_slice(&0_i32.to_be_bytes());
    payload.extend_from_slice(&1_i16.to_be_bytes());
    payload.extend_from_slice(&i32::try_from(field.len()).expect("length").to_be_bytes());
    payload.extend_from_slice(field);
    payload.extend_from_slice(&(-1_i16).to_be_bytes());
    payload
}

pub(super) fn run_binary_copy(column_type: &str, field: &[u8]) -> Vec<WireFrame> {
    run_binary_copy_after(&[], column_type, field)
}

pub(super) fn run_binary_copy_after(
    setup: &[&str],
    column_type: &str,
    field: &[u8],
) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for sql in setup {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .expect("setup");
        }
        cassie
            .execute_sql(
                &session,
                &format!("CREATE TABLE copy_codec_parity (value {column_type})"),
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
                "COPY copy_codec_parity (value) FROM STDIN WITH (FORMAT BINARY)",
            )],
        )
        .await;
        assert_eq!(support::read_wire_frame(&mut reader).await.0, b'G');
        support::write_frames(
            &mut writer,
            vec![
                support::copy_data_frame(&binary_copy_payload(field)),
                support::copy_done_frame(),
            ],
        )
        .await;
        let frames = support::read_frames_until_ready(&mut reader).await;
        server.stop().await;
        frames
    })
}

pub(super) fn assert_copy_utf8_error(frames: &[WireFrame], byte: &str, label: &str) {
    assert_eq!(
        support::error_code(frames).as_deref(),
        Some("22021"),
        "{label} {byte}: {:?}",
        error_message(frames)
    );
    assert_eq!(
        error_message(frames).as_deref(),
        Some(format!("invalid byte sequence for encoding \"UTF8\": {byte}").as_str())
    );
}

#[test]
fn should_reject_binary_copy_text_fields_with_nul_or_invalid_utf8() {
    // Arrange
    let cases: [(&str, &[u8], &str); 6] = [
        ("TEXT", b"a\0b", "0x00"),
        ("TEXT", b"a\xff", "0xff"),
        ("VARCHAR(8)", b"a\0b", "0x00"),
        ("CHAR(4)", b"a\0b", "0x00"),
        ("VARCHAR(8)", b"a\xff", "0xff"),
        ("CHAR(4)", b"a\xff", "0xff"),
    ];

    for (column_type, field, byte) in cases {
        // Act
        let frames = run_binary_copy(column_type, field);

        // Assert
        assert_copy_utf8_error(&frames, byte, column_type);
    }
}

#[test]
fn should_reject_binary_copy_json_array_text_given_invalid_text_bytes() {
    // Arrange
    let text_array_nul = binary_array(1, 0, 25, &[(1, 1)], &[Some(vec![0x61, 0x00])]);
    let cases: [(&str, Vec<u8>, &str); 5] = [
        ("JSON", b"\"a\0b\"".to_vec(), "0x00"),
        ("JSON", b"\"a\xff\"".to_vec(), "0xff"),
        ("JSONB", b"\x01\"a\0b\"".to_vec(), "0x00"),
        ("JSONB", b"\x01\"a\xff\"".to_vec(), "0xff"),
        ("TEXT[]", text_array_nul, "0x00"),
    ];

    for (column_type, field, byte) in cases {
        // Act
        let frames = run_binary_copy(column_type, &field);

        // Assert
        assert_copy_utf8_error(&frames, byte, column_type);
    }
}

#[test]
fn should_reject_binary_copy_jsonb_array_elements_with_nul_or_invalid_utf8() {
    // Arrange
    let nul = binary_array(1, 0, 3_802, &[(1, 1)], &[Some(b"\x01\"a\0b\"".to_vec())]);
    let invalid = binary_array(1, 0, 3_802, &[(1, 1)], &[Some(b"\x01\"a\xff\"".to_vec())]);

    for (field, byte) in [(nul, "0x00"), (invalid, "0xff")] {
        // Act
        let frames = run_binary_copy("JSONB[]", &field);

        // Assert
        assert_copy_utf8_error(&frames, byte, "JSONB[]");
    }
}

#[test]
fn should_reject_binary_copy_enum_labels_with_nul_or_invalid_utf8() {
    // Arrange
    let setup = ["CREATE TYPE copy_parity_mood AS ENUM ('happy', 'sad')"];

    for (field, byte) in [(b"ha\0".as_slice(), "0x00"), (b"ha\xff".as_slice(), "0xff")] {
        // Act
        let frames = run_binary_copy_after(&setup, "copy_parity_mood", field);

        // Assert
        assert_copy_utf8_error(&frames, byte, "enum");
    }
}
