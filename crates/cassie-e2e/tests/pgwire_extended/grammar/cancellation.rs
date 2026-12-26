use super::*;
pub(super) const TABLESAMPLE_PHASE_LIMIT: Duration = Duration::from_secs(5);

pub(super) async fn read_tablesample_phase(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    phase: &str,
) -> Vec<(u8, Vec<u8>)> {
    tokio::time::timeout(
        TABLESAMPLE_PHASE_LIMIT,
        wire::read_frames_until_ready(reader),
    )
    .await
    .unwrap_or_else(|error| panic!("TABLESAMPLE {phase} timed out before ReadyForQuery: {error}"))
}

pub(super) async fn cancel_tablesample_query(
    addr: std::net::SocketAddr,
    process_id: i32,
    secret_key: i32,
) {
    use tokio::io::AsyncReadExt as _;

    tokio::time::timeout(TABLESAMPLE_PHASE_LIMIT, async {
        let mut socket = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect to send TABLESAMPLE CancelRequest");
        socket
            .write_all(&wire::cancel_request_frame(process_id, secret_key))
            .await
            .expect("write TABLESAMPLE CancelRequest");
        socket
            .shutdown()
            .await
            .expect("half-close the TABLESAMPLE CancelRequest connection");
        let mut response = [0; 1];
        assert_eq!(
            socket
                .read(&mut response)
                .await
                .expect("read CancelRequest EOF"),
            0,
            "TABLESAMPLE CancelRequest must return no response bytes"
        );
    })
    .await
    .expect("TABLESAMPLE CancelRequest did not finish");
}

#[test]
fn should_cancel_tablesample_filter_without_partial_rows_or_stale_state() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // Act
    let (setup, inserted, baseline, canceled, recovery) = runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("Cassie");
        cassie
            .startup()
            .expect("start TABLESAMPLE cancellation fixture");
        let server = wire::spawn_server(cassie).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("query connection");
        let (mut reader, mut writer) = socket.into_split();
        let (process_id, secret_key) = tokio::time::timeout(
            TABLESAMPLE_PHASE_LIMIT,
            wire::complete_startup_with_backend_key(&mut reader, &mut writer),
        )
        .await
        .expect("TABLESAMPLE startup did not return a backend key and ReadyForQuery");

        wire::write_frames(
            &mut writer,
            vec![wire::simple_query_frame(
                "CREATE TABLE issue_800_sample_cancel_rows (id INT)",
            )],
        )
        .await;
        let setup = read_tablesample_phase(&mut reader, "table setup").await;

        wire::write_frames(
            &mut writer,
            vec![wire::simple_query_frame(
                "INSERT INTO issue_800_sample_cancel_rows VALUES (1), (2), (3)",
            )],
        )
        .await;
        let inserted = read_tablesample_phase(&mut reader, "row setup").await;

        wire::write_frames(
            &mut writer,
            vec![wire::simple_query_frame(
                "SELECT id FROM issue_800_sample_cancel_rows \
                 TABLESAMPLE BERNOULLI (100) \
                 WHERE pg_sleep_for(INTERVAL '0 seconds') IS NOT NULL ORDER BY id",
            )],
        )
        .await;
        let baseline = read_tablesample_phase(&mut reader, "baseline query").await;

        let (_pause, entered, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        wire::write_frames(
            &mut writer,
            vec![wire::simple_query_frame(
                "SELECT id FROM issue_800_sample_cancel_rows \
                 TABLESAMPLE BERNOULLI (100) \
                 WHERE pg_sleep_for(INTERVAL '60 seconds') IS NOT NULL ORDER BY id",
            )],
        )
        .await;
        tokio::task::spawn_blocking(move || entered.recv_timeout(TABLESAMPLE_PHASE_LIMIT))
            .await
            .expect("TABLESAMPLE sleep-entry observer task")
            .expect("TABLESAMPLE cancellation query did not enter its sleep filter");
        cancel_tablesample_query(server.addr, process_id, secret_key).await;
        resume
            .send(())
            .expect("resume the canceled TABLESAMPLE filter");
        let canceled = read_tablesample_phase(&mut reader, "canceled query").await;

        wire::write_frames(&mut writer, vec![wire::simple_query_frame("SELECT 45")]).await;
        let recovery = read_tablesample_phase(&mut reader, "recovery query").await;

        drop(reader);
        drop(writer);
        server.stop().await;
        (setup, inserted, baseline, canceled, recovery)
    });

    // Assert
    assert_eq!(wire::error_code(&setup), None);
    assert_eq!(wire::error_code(&inserted), None);
    assert_eq!(wire::error_code(&baseline), None);
    assert_eq!(
        wire::data_rows(&baseline),
        vec![
            vec![Some("1".to_owned())],
            vec![Some("2".to_owned())],
            vec![Some("3".to_owned())],
        ]
    );
    assert_eq!(wire::error_code(&canceled).as_deref(), Some("57014"));
    assert_eq!(
        wire::data_rows(&canceled),
        Vec::<Vec<Option<String>>>::new()
    );
    assert_eq!(canceled.iter().filter(|(tag, _)| *tag == b'C').count(), 0);
    assert_eq!(
        canceled.last(),
        Some(&(b'Z', vec![b'I'])),
        "canceled TABLESAMPLE statement must return an idle ReadyForQuery"
    );
    assert_eq!(wire::error_code(&recovery), None);
    assert_eq!(
        wire::data_rows(&recovery),
        vec![vec![Some("45".to_owned())]]
    );
}
