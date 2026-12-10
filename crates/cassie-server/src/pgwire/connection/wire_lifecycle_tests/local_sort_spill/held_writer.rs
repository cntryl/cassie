//! Cancellation while the published writer owns a real scratch file and its lock.

use super::super::{assert_row, Pause, WorkerBoundary};
use super::{
    assert_error, begin_sorted_portal, refuse_next_local_sort_workspace, run_test, send_execute,
    Server,
};
use crate::app::transport::portal::held_scratch_test::{open_local, NativeCancelProbe, ScratchIo};
use std::future::Future;
use std::num::NonZeroUsize;
use std::time::Duration;

async fn phase<T>(label: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .unwrap_or_else(|_| panic!("held writer test timed out during {label}"))
}

#[test]
fn should_cancel_a_held_sort_writer_before_emitting_a_datarow() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.pgwire_max_connections = 2;
        config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(2 * 1024 * 1024);
        let io = ScratchIo::default();
        let server = Server::bind_with(config, |directory, config| {
            open_local(directory, config, io.clone())
        })
        .await;
        let mut owner = server.connect().await;
        let mut observer = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let runtime = server.cassie.runtime();
        let before = runtime.shared_query_memory_bytes_for_sort_test();
        let mut fs_gate = io.arm();
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        let mut dispatch = Pause::install(
            &server.cassie,
            "pgwire_extended_query",
            WorkerBoundary::Before,
        );

        // Act
        send_execute(&mut owner, 1).await;
        let admission = phase("blocking worker admission", dispatch.wait())
            .await
            .expect("owned wire connection")
            .upgrade()
            .expect("live listener slots");
        dispatch.release();
        let written = phase("physical scratch file write", fs_gate.write_started()).await;
        let before_release = written.metadata().unwrap().len();
        let mut native = NativeCancelProbe::install();
        phase("authenticated CancelRequest", owner.cancel(server.address)).await;
        phase("native cancellation flag", native.requested()).await;
        drop(native);
        let independent = phase("independent SELECT 1", async {
            observer.simple(b"SELECT 1\0").await;
            observer.through_ready().await
        })
        .await;
        assert!(runtime.try_acquire_pgwire_sort_spill().is_err());
        assert_eq!(admission.available_permits(), 0);
        fs_gate.release_write();

        let unlink = phase("native scratch unlink", fs_gate.unlink_started()).await;
        let during_unlink = runtime.shared_query_memory_bytes_for_sort_test();
        let pending = unlink.is_dir();
        let instance_held = runtime.try_acquire_pgwire_sort_spill().is_err();
        let connection_held = admission.available_permits() == 0;
        fs_gate.release_unlink();
        let cancelled = phase("cancelled Execute", owner.through_ready()).await;

        // Assert
        assert!(before_release > 0);
        assert_eq!(written.parent(), Some(unlink.as_path()));
        assert!(pending);
        assert_row(&independent, b'1');
        assert!(instance_held);
        assert!(connection_held);
        assert!(during_unlink >= before + 14 * 1024);
        assert_error(&cancelled, b"C57014");
        assert_eq!(
            cancelled.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(cancelled.last().unwrap().1.as_slice(), b"E");
        assert_eq!(server.run_count(), 0);
        assert!(runtime.try_acquire_pgwire_sort_spill().is_ok());
        phase("server shutdown", server.stop()).await;
    });
}
