//! Cancel requests for BACKUP DATABASE and RESTORE DATABASE.

use tokio::io::AsyncWriteExt as _;

use super::{
    assert_cancellation, assert_connection_reusable, run_test, Cassie, Pause, WireHarness,
    WorkerBoundary,
};

const RESTORE: &[u8] = b"RESTORE DATABASE restored FROM STDIN\0";

fn image(cassie: &Cassie) -> Vec<u8> {
    let mut backup = cassie.begin_database_backup("postgres").unwrap();
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().unwrap() {
        image.extend(chunk);
    }
    image
}

/// Refs #2950
#[test]
fn should_cancel_a_running_database_backup() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        harness.query("CREATE TABLE wide (body TEXT)").unwrap();
        harness
            .query("INSERT INTO wide SELECT repeat('x', 200000) FROM generate_series(1, 1)")
            .unwrap();
        assert!(image(&harness.cassie).len() > 200_000);
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_database_backup_chunk",
            WorkerBoundary::After,
        );

        // Act
        client.simple(b"BACKUP DATABASE postgres TO STDOUT\0").await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert_eq!(
            messages.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"HdEZ"
        );
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

/// Refs #2950
#[test]
fn should_cancel_a_database_restore_before_it_is_published() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        let image = image(&harness.cassie);
        let mut pause = Pause::install(
            &harness.cassie,
            "pgwire_database_restore_finish",
            WorkerBoundary::Before,
        );

        // Act
        client.simple(RESTORE).await;
        assert_eq!(client.read_frame().await.0, b'G');
        client.send(b'd', &image).await;
        client.send(b'c', &[]).await;
        pause.wait().await;
        client.cancel(harness.address).await;
        pause.release();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert!(harness
            .cassie
            .midge
            .get_database("restored")
            .unwrap()
            .is_none());
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

/// Refs #2950
#[test]
fn should_keep_reading_whole_frames_after_a_restore_is_canceled_inside_one() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        client.simple(RESTORE).await;
        assert_eq!(client.read_frame().await.0, b'G');

        // Act
        client
            .socket
            .write_all(&[b'd', 0, 0, 0, 12, b'C', b'A'])
            .await
            .unwrap();
        client.cancel(harness.address).await;
        client.socket.write_all(b"SSIEDB").await.unwrap();
        let messages = client.through_ready().await;

        // Assert
        assert_cancellation(&messages);
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}
