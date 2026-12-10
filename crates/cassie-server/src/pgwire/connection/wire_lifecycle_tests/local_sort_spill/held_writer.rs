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

#[test]
fn should_retire_a_native_writer_after_its_unreceived_cancel_handle_is_abandoned() {
    run_test(async {
        // Arrange
        use super::super::super::worker_lease::with_drained_connection_lease;
        use super::super::super::{extended::hold_sort_spill_handoff_for_test, run_connection};
        use super::{seed, Directory};
        use std::sync::Arc;
        use tokio::{net::TcpListener, sync::Semaphore};

        let config = Server::config(None);
        let password = config.password.clone();
        let directory = Directory(
            std::env::temp_dir().join(format!("cassie-held-writer-{}", uuid::Uuid::new_v4())),
        );
        let io = ScratchIo::default();
        let cassie = Arc::new(open_local(&directory.0, config.clone(), io.clone()).unwrap());
        cassie.startup().unwrap();
        seed(&cassie);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let slots = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&slots).acquire_owned().await.unwrap();
        let worker_cassie = Arc::clone(&cassie);
        let waiter = tokio::spawn(async move {
            let (socket, peer) = listener.accept().await.unwrap();
            with_drained_connection_lease(permit, async move {
                run_connection(socket, worker_cassie, config, None, false, peer.ip()).await;
            })
            .await;
        });
        let mut client = super::Client::connect(address, &password).await;
        begin_sorted_portal(&mut client).await;
        let _handoff = hold_sort_spill_handoff_for_test(&cassie);
        let _pressure = refuse_next_local_sort_workspace(&cassie);
        let mut fs_gate = io.arm();

        // Act
        send_execute(&mut client, 1).await;
        let path = phase(
            "native write after publishing the unreceived handle",
            fs_gate.write_started(),
        )
        .await;
        let mut native = NativeCancelProbe::install();
        waiter.abort();
        let aborted = waiter.await.unwrap_err().is_cancelled();
        phase(
            "native cancellation from dropped handoff",
            native.requested(),
        )
        .await;
        drop(native);
        fs_gate.release_write();
        let unlink = phase("unlink after dropped connection", fs_gate.unlink_started()).await;
        let connection_held = slots.try_acquire().is_err();
        let instance_held = cassie.runtime().try_acquire_pgwire_sort_spill().is_err();
        fs_gate.release_unlink();
        let permit = phase(
            "listener lease released after native retirement",
            slots.acquire(),
        )
        .await
        .unwrap();

        // Assert
        assert!(aborted);
        assert!(connection_held);
        assert!(instance_held);
        assert_eq!(path.parent(), Some(unlink.as_path()));
        assert!(!unlink.exists());
        assert_eq!(permit.num_permits(), 1);
        assert!(cassie.runtime().try_acquire_pgwire_sort_spill().is_ok());
    });
}

#[test]
fn should_refuse_a_second_spill_on_the_same_connection_until_unlink() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.pgwire_sort_spill.as_mut().unwrap().max_owners =
            NonZeroUsize::new(2).unwrap();
        let io = ScratchIo::default();
        let server = Server::bind_with(config, |directory, config| {
            open_local(directory, config, io.clone())
        })
        .await;
        let mut owner = server.connect().await;
        let mut gate = io.arm();
        begin_sorted_portal(&mut owner).await;
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        send_execute(&mut owner, 1).await;
        let path = phase("first owner write", gate.write_started()).await;
        gate.release_write();
        super::assert_suspended(&owner.through_ready().await, 1);
        drop(pressure);

        // Act
        owner.simple(b"ROLLBACK\0").await;
        super::assert_complete(&owner.through_ready().await, b"ROLLBACK\0");
        let unlink = phase(
            "owned retirement from transaction end",
            gate.unlink_started(),
        )
        .await;
        let runtime = server.cassie.runtime();
        let other_instance_slot = runtime.try_acquire_pgwire_sort_spill().unwrap();
        assert!(other_instance_slot.is_some());
        drop(other_instance_slot);

        owner.simple(b"BEGIN\0").await;
        super::assert_complete(&owner.through_ready().await, b"BEGIN\0");
        owner
            .send(b'B', b"sorted\0ordered_stmt\0\0\0\0\0\0\0")
            .await;
        owner.send(b'S', &[]).await;
        let rebound = owner.through_ready().await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        let refused = super::execute(&mut owner, 1).await;
        let old_is_live = unlink.is_dir();
        gate.release_unlink();

        // Assert
        assert_eq!(
            rebound.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"2Z"
        );
        assert_eq!(path.parent(), Some(unlink.as_path()));
        assert!(old_is_live);
        assert_error(&refused, b"C54000");
        assert_error(&refused, b"Mconnection already owns a sorted spill");
        phase("server shutdown", server.stop()).await;
    });
}

#[test]
fn should_reclaim_a_native_sort_on_statement_deadline_before_the_next_page() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        super::assert_suspended(&super::execute(&mut owner, 1).await, 1);
        assert!(server.run_count() > 0);
        owner.simple(b"SET LOCAL statement_timeout = '2s'\0").await;
        super::assert_complete(&owner.through_ready().await, b"SET\0");
        let mut page = Pause::install(
            &server.cassie,
            "pgwire_sorted_portal_page",
            WorkerBoundary::Before,
        );
        let mut native = NativeCancelProbe::install();

        // Act
        send_execute(&mut owner, 1).await;
        phase("resumed blocking page", page.wait()).await;
        phase(
            "native cancellation at the statement deadline",
            native.requested(),
        )
        .await;
        drop(native);
        page.release();
        let expired = phase("timed out Execute", owner.through_ready()).await;

        // Assert
        assert_error(&expired, b"C57014");
        assert_eq!(
            expired.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        phase("server shutdown", server.stop()).await;
    });
}

#[test]
fn should_keep_the_initial_execute_charged_through_a_late_stage_cancel() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(2 * 1024 * 1024);
        let io = ScratchIo::default();
        let server = Server::bind_with(config, |directory, config| {
            open_local(directory, config, io.clone())
        })
        .await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let runtime = server.cassie.runtime();
        let mut fs_gate = io.arm();
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        let mut handoff = Pause::install(
            &server.cassie,
            "pgwire_extended_query",
            WorkerBoundary::After,
        );

        // Act
        send_execute(&mut owner, 1).await;
        let written = phase("physical writer", fs_gate.write_started()).await;
        fs_gate.release_write();
        phase("completed stage before first page", handoff.wait()).await;
        let staged_bytes = runtime.snapshot().query.current_accounted_memory_bytes;

        let mut native = NativeCancelProbe::install();
        phase(
            "authenticated late CancelRequest",
            owner.cancel(server.address),
        )
        .await;
        phase("native cancellation flag", native.requested()).await;
        drop(native);
        let unlink = phase("held native unlink", fs_gate.unlink_started()).await;
        handoff.release();
        let retiring_bytes = runtime.snapshot().query.current_accounted_memory_bytes;
        let capacity_held = runtime.try_acquire_pgwire_sort_spill().is_err();
        fs_gate.release_unlink();
        let cancelled = phase("cancel before first page", owner.through_ready()).await;

        // Assert
        assert_eq!(written.parent(), Some(unlink.as_path()));
        assert!(staged_bytes >= 14 * 1024);
        assert!(retiring_bytes >= 14 * 1024);
        assert!(capacity_held);
        assert_error(&cancelled, b"C57014");
        assert_eq!(
            cancelled.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        assert!(runtime.try_acquire_pgwire_sort_spill().is_ok());
        phase("server shutdown", server.stop()).await;
    });
}
