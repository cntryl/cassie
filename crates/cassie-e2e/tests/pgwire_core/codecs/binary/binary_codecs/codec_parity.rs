// PostgreSQL 18.6 parity for bind-parameter codecs (raw wire probes).

const TEXT_ARRAY_OID: i32 = 1_009;
const INT4_ARRAY_OID: i32 = 1_007;

fn int4_element(value: i32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn binary_array(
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
                bytes.extend_from_slice(&i32::try_from(element.len()).expect("length").to_be_bytes());
                bytes.extend_from_slice(element);
            }
            None => bytes.extend_from_slice(&(-1_i32).to_be_bytes()),
        }
    }
    bytes
}

fn run_single_parameter(sql: &str, oid: i32, format: i16, parameter: &[u8]) -> Vec<WireFrame> {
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

fn run_no_parameter(sql: &str) -> Vec<WireFrame> {
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let (frames, server) = start_extended_query(
            cassie,
            support::parse_frame("codec_parity_stmt", sql),
            support::bind_frame_with_formats("codec_parity_portal", "codec_parity_stmt", &[], &[], &[0]),
            support::execute_frame("codec_parity_portal"),
        )
        .await;
        server.stop().await;
        frames
    })
}

fn first_cell(frames: &[WireFrame]) -> Option<String> {
    support::data_rows(frames)
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next().flatten())
}

fn assert_cell(frames: &[WireFrame], expected: &str) {
    assert_eq!(
        support::error_code(frames),
        None,
        "unexpected error for expected cell {expected}"
    );
    assert_eq!(first_cell(frames).as_deref(), Some(expected));
}

fn assert_sqlstate(frames: &[WireFrame], expected: &str) {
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
    // Arrange / Act
    let frames = run_single_parameter("SELECT $1::json", 114, 0, b"{bad");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_invalid_jsonb_text_parameter_as_invalid_text_representation() {
    // Arrange / Act
    let frames = run_single_parameter("SELECT $1::jsonb", 3802, 0, b"{bad");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_malformed_array_text_parameter_as_invalid_text_representation() {
    // Arrange / Act
    let frames = run_single_parameter("SELECT $1::int4[]", INT4_ARRAY_OID, 0, b"{1,");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_report_invalid_numeric_text_parameter_as_invalid_text_representation() {
    // Arrange / Act
    let frames = run_single_parameter("SELECT $1::numeric", 1_700, 0, b"abc");

    // Assert
    assert_sqlstate(&frames, "22P02");
}

#[test]
fn should_reject_uuid_text_parameter_with_surrounding_whitespace() {
    // Arrange / Act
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
    // Arrange / Act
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
    // Arrange / Act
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
    // Arrange / Act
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
