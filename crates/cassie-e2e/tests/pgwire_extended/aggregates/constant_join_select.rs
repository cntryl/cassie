//! A constant select over a join returns one row per match over both protocols.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use std::time::Duration;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const JOIN: &str = "FROM members m JOIN roles r ON r.id = m.role_id";

async fn row_count(
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    frames: Vec<Vec<u8>>,
) -> usize {
    wire::write_frames(writer, frames).await;
    let replies = wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await;
    assert_eq!(
        wire::error_code(&replies),
        None,
        "wire replies: {replies:?}"
    );
    wire::data_rows(&replies).len()
}

fn extended(sql: &str, parameter: &str) -> Vec<Vec<u8>> {
    vec![
        wire::parse_frame_with_types("", sql, &[23]),
        wire::bind_frame_with_formats("", "", &[0], &[Some(parameter.as_bytes())], &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]
}

#[test]
fn should_return_one_row_per_match_for_a_constant_join_select_over_both_protocols() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
        crate::support_sql::test_root_password().clone_into(&mut config.password);
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE roles (id INT PRIMARY KEY, name TEXT)",
            "CREATE TABLE members (person INT, role_id INT)",
            "INSERT INTO roles VALUES (1, 'admin')",
            "INSERT INTO members VALUES (1, 1), (2, 1), (3, 1)",
        ] {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .expect("seed rows");
        }
        let server = wire::spawn_server(cassie.clone()).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup(&mut reader, &mut writer).await;

        // Act
        let simple_none = row_count(
            &mut reader,
            &mut writer,
            vec![wire::simple_query_frame(&format!(
                "SELECT 1 {JOIN} WHERE m.person = 7 AND r.name = 'admin'"
            ))],
        )
        .await;
        let simple_all = row_count(
            &mut reader,
            &mut writer,
            vec![wire::simple_query_frame(&format!("SELECT 1 {JOIN}"))],
        )
        .await;
        let extended_sql = format!("SELECT 1 {JOIN} WHERE m.person = $1 AND r.name = 'admin'");
        let extended_none = row_count(&mut reader, &mut writer, extended(&extended_sql, "7")).await;
        let extended_match =
            row_count(&mut reader, &mut writer, extended(&extended_sql, "2")).await;
        let selected_parameter = row_count(
            &mut reader,
            &mut writer,
            extended(&format!("SELECT $1 {JOIN}"), "5"),
        )
        .await;

        // Assert
        assert_eq!(
            (
                simple_none,
                simple_all,
                extended_none,
                extended_match,
                selected_parameter
            ),
            (0, 3, 0, 1, 3)
        );
        drop(reader);
        drop(writer);
        server.stop().await;
    });
}
