//! An undeclared parameter compared with the outer `id` of a subquery takes
//! that column's type. Expected values come from PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::TcpStream;

const SETUP: [&str; 4] = [
    "CREATE TABLE parent (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE child (parent_id INT, w INT)",
    "INSERT INTO parent VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO child VALUES (1, 100), (2, 200)",
];

async fn seed(session: &mut WireSession) {
    for statement in SETUP {
        session.rows(statement).await;
    }
}

fn rows(values: &[&[Option<&str>]]) -> Rows {
    values
        .iter()
        .map(|row| row.iter().map(|value| value.map(str::to_owned)).collect())
        .collect()
}

#[test]
fn should_type_a_parameter_beside_an_outer_id_in_a_query() {
    // Arrange
    let cases = [
        (
            "SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id AND id = $1)",
            rows(&[&[Some("10")]]),
        ),
        (
            "SELECT v, (SELECT w FROM child WHERE parent_id = id AND id = $1) AS w FROM parent ORDER BY v",
            rows(&[
                &[Some("10"), Some("100")],
                &[Some("20"), None],
                &[Some("30"), None],
            ]),
        ),
        (
            "SELECT v FROM parent WHERE 200 IN (SELECT w FROM child WHERE parent_id = id AND id > $1)",
            rows(&[&[Some("20")]]),
        ),
        (
            "SELECT p.v, c.w FROM parent p CROSS JOIN LATERAL (SELECT w FROM child WHERE parent_id = id AND id = $1) c",
            rows(&[&[Some("10"), Some("100")]]),
        ),
    ];

    // Act
    let actual = cases.clone().map(|(sql, _)| {
        let rows = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            session.extended_rows(sql, &["1"]).await
        });
        (sql, rows)
    });

    // Assert
    assert_eq!(actual, cases);
}

#[test]
fn should_type_a_parameter_beside_an_outer_id_in_a_write() {
    // Arrange
    let cases = [
        (
            "DELETE FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id AND id = $1)",
            rows(&[&[Some("10")]]),
        ),
        (
            "UPDATE parent SET v = (SELECT w FROM child WHERE parent_id = id AND id = $1) WHERE v = 10",
            rows(&[&[Some("20")], &[Some("30")], &[Some("100")]]),
        ),
    ];

    // Act
    let actual = cases.clone().map(|(sql, _)| {
        let rows = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            session.extended_rows(sql, &["1"]).await;
            session.rows("SELECT v FROM parent ORDER BY v").await
        });
        (sql, rows)
    });

    // Assert
    assert_eq!(actual, cases);
}

async fn exchange(
    reader: &mut ReadHalf<TcpStream>,
    writer: &mut WriteHalf<TcpStream>,
    frames: Vec<Vec<u8>>,
) -> Vec<(u8, Vec<u8>)> {
    wire::write_frames(writer, frames).await;
    wire::read_frames_until_ready_within(reader, Duration::from_secs(10)).await
}

fn execute_named() -> Vec<Vec<u8>> {
    vec![
        wire::bind_frame("", "linked", &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]
}

#[test]
fn should_describe_the_outer_column_type_for_a_parameter_beside_an_outer_id() {
    // Arrange
    let sql =
        "SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id AND id = $1)";

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let (mut reader, mut writer) = connect(&fixture.cassie).await;
        let frames = exchange(
            &mut reader,
            &mut writer,
            vec![
                wire::parse_frame("linked", sql),
                wire::describe_statement_frame("linked"),
                wire::sync_frame(),
            ],
        )
        .await;
        writer.shutdown().await.expect("close");
        frames
            .iter()
            .find(|(tag, _)| *tag == b't')
            .map(|(_, payload)| wire::parse_parameter_description(payload))
    });

    // Assert
    assert_eq!(actual, Some(vec![23]));
}

async fn connect(cassie: &cassie::app::Cassie) -> (ReadHalf<TcpStream>, WriteHalf<TcpStream>) {
    let server = wire::spawn_server(cassie.clone()).await;
    let socket = TcpStream::connect(server.addr)
        .await
        .expect("connect pgwire");
    let (mut reader, mut writer) = tokio::io::split(socket);
    wire::complete_startup(&mut reader, &mut writer).await;
    (reader, writer)
}

#[test]
fn should_read_an_added_inner_id_given_a_statement_prepared_before_it() {
    // Arrange
    let sql =
        "SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v";

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let (mut reader, mut writer) = connect(&fixture.cassie).await;
        let parse = vec![wire::parse_frame("linked", sql), wire::sync_frame()];
        exchange(&mut reader, &mut writer, parse).await;
        let before = exchange(&mut reader, &mut writer, execute_named()).await;
        session.rows("ALTER TABLE child ADD COLUMN id INT").await;
        let after = exchange(&mut reader, &mut writer, execute_named()).await;
        (
            wire::data_rows(&before),
            wire::error_code(&after),
            wire::data_rows(&after),
        )
    });

    // Assert
    assert_eq!(
        actual,
        (rows(&[&[Some("10")], &[Some("20")]]), None, rows(&[]))
    );
}
