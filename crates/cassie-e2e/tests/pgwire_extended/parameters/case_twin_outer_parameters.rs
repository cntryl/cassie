//! An undeclared parameter compared with an outer column in a subquery takes
//! that column's type, although an inner table's name differs from the outer
//! one only in case. Expected values come from PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

const SETUP: [&str; 8] = [
    "CREATE TABLE \"Mix\" (u INT, v INT)",
    "CREATE TABLE mix (u INT, w INT)",
    "CREATE TABLE \"Code\" (k INT)",
    "CREATE TABLE code (k TEXT)",
    "INSERT INTO \"Mix\" VALUES (1, 10), (2, 20)",
    "INSERT INTO mix VALUES (1, 100)",
    "INSERT INTO \"Code\" VALUES (1), (2)",
    "INSERT INTO code VALUES ('x')",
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
fn should_type_a_parameter_by_the_outer_table_beside_its_twin() {
    // Arrange
    let cases = [
        (
            "SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u AND \"Mix\".v = $1)",
            "10",
            rows(&[&[Some("10")]]),
        ),
        (
            "SELECT k FROM \"Code\" WHERE EXISTS (SELECT 1 FROM code WHERE \"Code\".k = $1)",
            "2",
            rows(&[&[Some("2")]]),
        ),
    ];

    // Act
    let actual = cases.clone().map(|(sql, parameter, _)| {
        let rows = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            session.extended_rows(sql, &[parameter]).await
        });
        (sql, parameter, rows)
    });

    // Assert
    assert_eq!(actual, cases);
}

#[test]
fn should_delete_by_a_parameter_beside_a_twin() {
    // Arrange
    let sql = "DELETE FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u AND \"Mix\".v = $1)";

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        session.extended_rows(sql, &["10"]).await;
        session.rows("SELECT v FROM \"Mix\" ORDER BY v").await
    });

    // Assert
    assert_eq!(actual, rows(&[&[Some("20")]]));
}

#[test]
fn should_describe_the_outer_type_for_a_parameter_beside_a_twin() {
    // Arrange
    let sql = "SELECT k FROM \"Code\" WHERE EXISTS (SELECT 1 FROM code WHERE \"Code\".k = $1)";

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let server = wire::spawn_server(fixture.cassie.clone()).await;
        let socket = TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        wire::write_frames(
            &mut writer,
            vec![
                wire::parse_frame("twin", sql),
                wire::describe_statement_frame("twin"),
                wire::sync_frame(),
            ],
        )
        .await;
        let frames =
            wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await;
        writer.shutdown().await.expect("close");
        frames
            .iter()
            .find(|(tag, _)| *tag == b't')
            .map(|(_, payload)| wire::parse_parameter_description(payload))
    });

    // Assert
    assert_eq!(actual, Some(vec![23]));
}
