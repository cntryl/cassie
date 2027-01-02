//! Open issues of the wire protocol that need single messages: each test
//! shows the right answers.

use crate::support_pgwire as wire;
use crate::support_sql_script::{sql, Database};
use std::time::Duration;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

const HANG_GUARD: Duration = Duration::from_secs(20);
const BINARY_COPY_SIGNATURE: &[u8] = b"PGCOPY\n\xff\r\n\0";

struct Client {
    runtime: tokio::runtime::Runtime,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

impl Client {
    fn with(setup: &[&str]) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("client runtime");
        let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
        cassie.startup().expect("server startup");
        let (reader, writer) = runtime.block_on(async {
            let server = wire::spawn_server(cassie).await;
            let socket = TcpStream::connect(server.addr).await.expect("connect");
            let (mut reader, mut writer) = socket.into_split();
            wire::complete_startup(&mut reader, &mut writer).await;
            (reader, writer)
        });
        let mut client = Self {
            runtime,
            reader,
            writer,
        };
        for statement in setup {
            let answer = client.send(vec![wire::simple_query_frame(statement)]);
            assert_eq!(wire::error_code(&answer), None, "setup failed: {statement}");
        }
        client
    }

    /// Sends `frames` and returns the answer through `ReadyForQuery`.
    fn send(&mut self, frames: Vec<Vec<u8>>) -> Vec<(u8, Vec<u8>)> {
        self.runtime.block_on(async {
            wire::write_frames(&mut self.writer, frames).await;
            wire::read_frames_until_ready_within(&mut self.reader, HANG_GUARD).await
        })
    }
}

/// A binary `COPY` stream with one `INT` column, without the trailer.
fn binary_copy_of(values: &[i32]) -> Vec<u8> {
    let mut stream = BINARY_COPY_SIGNATURE.to_vec();
    stream.extend([0; 8]);
    for value in values {
        stream.extend(1_i16.to_be_bytes());
        stream.extend(4_i32.to_be_bytes());
        stream.extend(value.to_be_bytes());
    }
    stream
}

fn text(value: &str) -> Vec<Vec<Option<String>>> {
    vec![vec![Some(value.to_owned())]]
}

/// Refs #2478.
#[test]
fn should_bind_a_statement_that_sql_prepared() {
    // Arrange
    let mut client = Client::with(&["PREPARE sq AS SELECT 1"]);

    // Act
    let answer = client.send(vec![
        wire::bind_frame("", "sq", &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);

    // Assert
    assert_eq!(wire::error_code(&answer), None);
    assert_eq!(wire::data_rows(&answer), text("1"));
}

/// Refs #2478.
#[test]
fn should_accept_a_parameter_of_a_composite_type() {
    // Arrange
    let mut client = Client::with(&[
        "CREATE TYPE pt AS (a INT, b TEXT)",
        "CREATE TABLE ct (id INT PRIMARY KEY, v pt)",
        "INSERT INTO ct VALUES (1, ROW(1, 'x')), (2, ROW(2, 'y'))",
    ]);
    let oid = client.send(vec![wire::simple_query_frame(
        "SELECT oid FROM pg_type WHERE typname = 'pt'",
    )]);
    let oid = wire::data_rows(&oid)[0][0].clone().expect("type OID");
    let oid = oid.parse::<i32>().expect("numeric type OID");
    let binary = [2_i32, 23, 4, 2, 25, 1]
        .into_iter()
        .flat_map(i32::to_be_bytes)
        .chain(*b"y")
        .collect::<Vec<_>>();

    // Act
    let answer = client.send(vec![
        wire::parse_frame_with_types("", "SELECT id FROM ct WHERE v = $1", &[oid]),
        wire::bind_frame("", "", &["(2,y)"]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);
    let reversed = client.send(vec![
        wire::parse_frame_with_types("", "SELECT id FROM ct WHERE $1 = v", &[oid]),
        wire::bind_frame("", "", &["(1,x)"]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);
    let binary_answer = client.send(vec![
        wire::parse_frame_with_types("", "SELECT id FROM ct WHERE v = $1", &[oid]),
        wire::bind_frame_with_formats("", "", &[1], &[Some(&binary)], &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);
    let malformed = client.send(vec![
        wire::parse_frame_with_types("", "SELECT id FROM ct WHERE v = $1", &[oid]),
        wire::bind_frame("", "", &["(1)"]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);

    // Assert
    assert_eq!(wire::error_code(&answer), None);
    assert_eq!(wire::data_rows(&answer), text("2"));
    assert_eq!(wire::error_code(&reversed), None);
    assert_eq!(wire::data_rows(&reversed), text("1"));
    assert_eq!(wire::error_code(&binary_answer), None);
    assert_eq!(wire::data_rows(&binary_answer), text("2"));
    assert_eq!(wire::error_code(&malformed).as_deref(), Some("22P02"));
}

/// Refs #2478.
#[test]
fn should_read_a_composite_timestamp_parameter_in_the_binding_session() {
    // Arrange
    let mut client = Client::with(&[
        "CREATE TYPE instant AS (at_time TIMESTAMPTZ)",
        "CREATE TABLE moments (id INT, value instant)",
        "INSERT INTO moments VALUES (1, ROW('2026-01-01 05:00:00+00'::timestamptz))",
        "SET TimeZone = 'America/New_York'",
    ]);
    let oid = client.send(vec![wire::simple_query_frame(
        "SELECT oid FROM pg_type WHERE typname = 'instant'",
    )]);
    let oid = wire::data_rows(&oid)[0][0]
        .as_ref()
        .expect("type OID")
        .parse::<i32>()
        .expect("numeric type OID");

    // Act
    let answer = client.send(vec![
        wire::parse_frame_with_types("", "SELECT id FROM moments WHERE value = $1", &[oid]),
        wire::bind_frame("", "", &["(2026-01-01 00:00:00)"]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);

    // Assert
    assert_eq!(wire::error_code(&answer), None);
    assert_eq!(wire::data_rows(&answer), text("1"));
}

/// Refs #2520.
#[test]
fn should_send_the_header_of_a_binary_copy_with_the_first_row() {
    // Arrange
    let mut client = Client::with(&[]);
    let copy = "COPY (SELECT g FROM generate_series(1, 2) g) TO STDOUT (FORMAT BINARY)";

    // Act
    let answer = client.send(vec![wire::simple_query_frame(copy)]);

    // Assert
    let sizes = answer
        .iter()
        .filter(|(tag, _)| *tag == b'd')
        .map(|(_, payload)| payload.len())
        .collect::<Vec<_>>();
    assert_eq!(sizes, [29, 10, 2]);
}

/// Refs #2550.
#[test]
fn should_accept_a_binary_copy_that_ends_after_complete_rows_without_the_trailer() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY)"]);
    let script = [
        sql("COPY t FROM STDIN BINARY")
            .copy_input(binary_copy_of(&[2, 3]))
            .completes("COPY 2"),
        sql("SELECT id FROM t ORDER BY id").returns(&["2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2550.
#[test]
fn should_accept_a_binary_copy_with_only_the_header() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY)"]);
    let statement = sql("COPY t FROM STDIN BINARY")
        .copy_input(binary_copy_of(&[]))
        .completes("COPY 0");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2550.
#[test]
fn should_refuse_a_binary_copy_that_ends_inside_a_row_without_the_trailer() {
    // Arrange
    let mut client = Client::with(&["CREATE TABLE t (id INT PRIMARY KEY)"]);
    let mut truncated = binary_copy_of(&[2, 3]);
    truncated.pop();
    let mut partial_count = binary_copy_of(&[2]);
    partial_count.push(0);
    let mut trailing_data = binary_copy_of(&[2]);
    trailing_data.extend([0xff, 0xff, 0]);

    // Act
    let answers = [truncated, partial_count, trailing_data].map(|payload| {
        client.runtime.block_on(async {
            wire::write_frames(
                &mut client.writer,
                vec![wire::simple_query_frame("COPY t FROM STDIN BINARY")],
            )
            .await;
            let (response_tag, _) = wire::read_wire_frame(&mut client.reader).await;
            assert_eq!(response_tag, b'G', "COPY should request binary input");
            wire::write_frames(
                &mut client.writer,
                vec![wire::copy_data_frame(&payload), wire::copy_done_frame()],
            )
            .await;
            wire::read_frames_until_ready_within(&mut client.reader, HANG_GUARD).await
        })
    });
    let stored_rows = client.send(vec![wire::simple_query_frame("SELECT count(*) FROM t")]);

    // Assert
    for answer in answers {
        assert!(
            wire::error_code(&answer).is_some(),
            "invalid binary stream must be refused"
        );
    }
    assert_eq!(wire::error_code(&stored_rows), None);
    assert_eq!(wire::data_rows(&stored_rows), text("0"));
}

/// Refs #2540.
#[test]
fn should_load_a_binary_copy_of_an_array_with_two_dimensions() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE ar (v INT[])"]);
    let dimensions = [2, 0, 23, 2, 1, 2, 1];
    let mut array = Vec::new();
    array.extend(dimensions.into_iter().flat_map(i32::to_be_bytes));
    for element in 1..=4_i32 {
        array.extend(4_i32.to_be_bytes());
        array.extend(element.to_be_bytes());
    }
    let mut stream = binary_copy_of(&[]);
    stream.extend(1_i16.to_be_bytes());
    let length = i32::try_from(array.len()).expect("array length");
    stream.extend(length.to_be_bytes());
    stream.extend(array);
    stream.extend((-1_i16).to_be_bytes());
    let script = [
        sql("COPY ar FROM STDIN BINARY")
            .copy_input(stream)
            .completes("COPY 1"),
        sql("SELECT v FROM ar").returns(&["{{1,2},{3,4}}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2550. A control: a stream that ends inside a row stays refused.
#[test]
fn should_refuse_a_binary_copy_that_ends_inside_a_row() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY)"]);
    let mut stream = binary_copy_of(&[2, 3]);
    stream.truncate(stream.len() - 2);
    let script = [
        sql("COPY t FROM STDIN BINARY")
            .copy_input(stream)
            .fails("22P04"),
        sql("SELECT count(*) FROM t").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2520.
#[test]
fn should_divide_a_binary_copy_of_no_row_as_well_as_one_row_as_postgresql_does() {
    // Arrange
    let mut client = Client::with(&[]);

    // Act
    let sizes = [0, 1].map(|last| {
        let copy =
            format!("COPY (SELECT g FROM generate_series(1, {last}) g) TO STDOUT (FORMAT BINARY)");
        client
            .send(vec![wire::simple_query_frame(&copy)])
            .iter()
            .filter(|(tag, _)| *tag == b'd')
            .map(|(_, payload)| payload.len())
            .collect::<Vec<_>>()
    });

    // Assert
    assert_eq!(sizes, [vec![21], vec![29, 2]]);
}

/// Refs #2282. A refusal of the cursor is the other accepted answer.
#[test]
fn should_mark_the_columns_of_a_binary_cursor_as_binary() {
    // Arrange
    let mut client = Client::with(&["BEGIN"]);
    let declared = client.send(vec![wire::simple_query_frame(
        "DECLARE c BINARY CURSOR FOR SELECT 1",
    )]);

    // Act
    let fetched = client.send(vec![wire::simple_query_frame("FETCH 1 FROM c")]);

    // Assert
    if let Some(code) = wire::error_code(&declared) {
        assert_eq!(code, "0A000");
    } else {
        let formats = fetched
            .iter()
            .filter(|(tag, _)| *tag == b'T')
            .flat_map(|(_, payload)| wire::parse_row_description(payload))
            .map(|column| column.format_code)
            .collect::<Vec<_>>();
        let values = fetched
            .iter()
            .filter(|(tag, _)| *tag == b'D')
            .map(|(_, payload)| payload.as_slice())
            .collect::<Vec<_>>();
        assert_eq!(formats, [1]);
        assert_eq!(values, [[0, 1, 0, 0, 0, 4, 0, 0, 0, 1].as_slice()]);
    }
}

/// One row of `bind_many` has four parameters; 8,192 rows pass 32,767 by one.
/// Refs #2833.
#[test]
fn should_bind_more_than_32767_parameters() {
    // Arrange
    const PARAMETERS: usize = 32_768;
    let mut client = Client::with(&["CREATE TABLE bind_many (a INT, b INT, c INT, d INT)"]);
    let rows = (0..PARAMETERS / 4)
        .map(|row| {
            let first = row * 4 + 1;
            format!("(${first},${},${},${})", first + 1, first + 2, first + 3)
        })
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("INSERT INTO bind_many VALUES {rows}");
    let values = vec!["7"; PARAMETERS];

    // Act
    let answer = client.send(vec![
        wire::parse_frame("many", &sql),
        wire::describe_statement_frame("many"),
        wire::bind_frame("", "many", &values),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);
    let stored = client.send(vec![wire::simple_query_frame(
        "SELECT count(*) FROM bind_many WHERE a = 7 AND d = 7",
    )]);

    // Assert
    assert_eq!(wire::error_code(&answer), None);
    let described = answer
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map(|(_, payload)| wire::parse_parameter_description(payload));
    assert_eq!(described, Some(vec![23; PARAMETERS]));
    assert_eq!(wire::data_rows(&stored), text("8192"));
}

/// The SQLSTATE of each `NoticeResponse` in `answer`.
fn notice_codes(answer: &[(u8, Vec<u8>)]) -> Vec<String> {
    answer
        .iter()
        .filter(|(tag, _)| *tag == b'N')
        .filter_map(|(_, payload)| {
            payload
                .split(|byte| *byte == 0)
                .find_map(|field| field.strip_prefix(b"C"))
                .map(|code| String::from_utf8_lossy(code).into_owned())
        })
        .collect()
}

/// Refs #2837.
#[test]
fn should_hide_notices_below_client_min_messages() {
    // Arrange
    const EXISTS: &str = "CREATE TABLE IF NOT EXISTS shown (id INT)";
    let mut client = Client::with(&["CREATE TABLE shown (id INT)"]);
    let levels = ["notice", "warning", "error"];

    // Act
    let codes = levels.map(|level| {
        client.send(vec![wire::simple_query_frame(&format!(
            "SET client_min_messages = {level}"
        ))]);
        let simple = client.send(vec![wire::simple_query_frame(EXISTS)]);
        let extended = client.send(vec![
            wire::parse_frame("", EXISTS),
            wire::bind_frame("", "", &[]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ]);
        let warning = client.send(vec![wire::simple_query_frame("COMMIT")]);
        let copy = client.send(vec![
            wire::simple_query_frame(
                "COPY shown FROM STDIN WITH (FORMAT CSV, ON_ERROR ignore, LOG_VERBOSITY verbose)",
            ),
            wire::copy_data_frame(b"1\nbad\n"),
            wire::copy_done_frame(),
        ]);
        assert_eq!(wire::error_code(&copy), None);
        (
            notice_codes(&simple),
            notice_codes(&extended),
            notice_codes(&warning),
            notice_codes(&copy).len(),
        )
    });

    // Assert
    let codes_of = |codes: &[&str]| {
        codes
            .iter()
            .map(|code| (*code).to_owned())
            .collect::<Vec<_>>()
    };
    let (exists, warning) = (codes_of(&["42P07"]), codes_of(&["25P01"]));
    assert_eq!(codes[0], (exists.clone(), exists, warning.clone(), 2));
    assert_eq!(codes[1], (vec![], vec![], warning, 0));
    assert_eq!(codes[2], (vec![], vec![], vec![], 0));
}

/// Refs #2900.
#[test]
fn should_describe_a_statement_that_sql_prepared_until_it_is_closed() {
    // Arrange
    let mut client = Client::with(&[
        "CREATE TABLE prepared_rows (id INT PRIMARY KEY)",
        "INSERT INTO prepared_rows VALUES (4)",
        "PREPARE declared(int) AS SELECT $1 + 1",
        "PREPARE inferred AS SELECT id FROM prepared_rows WHERE id = $1",
    ]);

    // Act
    let described = ["declared", "inferred"].map(|name| {
        client.send(vec![
            wire::describe_statement_frame(name),
            wire::sync_frame(),
        ])
    });
    let bound = client.send(vec![
        wire::bind_frame_with_formats("", "inferred", &[1], &[Some(&4_i32.to_be_bytes())], &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]);
    let closed = client.send(vec![
        wire::close_statement_frame("declared"),
        wire::sync_frame(),
    ]);
    let executed = client.send(vec![wire::simple_query_frame("EXECUTE declared(1)")]);
    let described_again = client.send(vec![
        wire::describe_statement_frame("declared"),
        wire::sync_frame(),
    ]);
    let kept = client.send(vec![wire::simple_query_frame("EXECUTE inferred(4)")]);

    // Assert
    for answer in &described {
        assert_eq!(wire::error_code(answer), None);
        let tags = answer.iter().map(|(tag, _)| *tag).collect::<Vec<_>>();
        assert_eq!(tags, [b't', b'T', b'Z']);
        assert_eq!(wire::parse_parameter_description(&answer[0].1), [23]);
        assert_eq!(wire::parse_row_description(&answer[1].1)[0].type_oid, 23);
    }
    assert_eq!(wire::data_rows(&bound), text("4"));
    assert_eq!(closed[0].0, b'3');
    assert_eq!(wire::error_code(&executed).as_deref(), Some("26000"));
    assert_eq!(wire::error_code(&described_again).as_deref(), Some("26000"));
    assert_eq!(wire::data_rows(&kept), text("4"));
}
