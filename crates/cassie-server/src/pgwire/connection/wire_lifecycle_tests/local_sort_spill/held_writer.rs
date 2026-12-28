//! Local spill ownership while the published writer holds real scratch files.

use super::super::{assert_row, Pause, WorkerBoundary};
use super::two_key_lifecycle::owner_run_bytes;
use super::{
    assert_complete, assert_error, begin_sorted_portal, refuse_next_local_sort_workspace, run_test,
    send_execute, Client, Frame, Server,
};
use crate::app::transport::portal::held_scratch_test::{
    open_local, NativeCancelProbe, ScratchIo, ScratchIoCounts,
};
use std::future::Future;
use std::num::{NonZeroU64, NonZeroUsize};
use std::time::Duration;

async fn phase<T>(label: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .unwrap_or_else(|_| panic!("held writer test timed out during {label}"))
}

const TWO_KEY_QUERY: &[u8] = b"SELECT account, message FROM event_sort ORDER BY message, account\0";
const OWNER_DISK_QUOTA: u64 = 20 * 1024;
const SHARED_QUERY_BUDGET: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum TwoKeyProtocol {
    Simple,
    UnnamedExtended,
}

impl TwoKeyProtocol {
    async fn send(self, client: &mut Client) {
        match self {
            Self::Simple => client.simple(TWO_KEY_QUERY).await,
            Self::UnnamedExtended => {
                client
                    .extended(TWO_KEY_QUERY.strip_suffix(&[0]).unwrap())
                    .await;
            }
        }
    }

    fn assert_failed(self, reply: &[Frame], state: &[u8]) {
        let expected = match self {
            Self::Simple => b"EZ".as_slice(),
            Self::UnnamedExtended => b"12EZ",
        };
        assert_eq!(
            reply.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            expected
        );
        super::super::assert_idle(reply);
        assert_error(reply, state);
    }

    fn assert_refused(self, reply: &[Frame], live_bytes: u64) {
        self.assert_failed(reply, b"C54000");
        let message = reply
            .iter()
            .find(|frame| frame.0 == b'E')
            .and_then(|frame| {
                frame.1.split(|byte| *byte == 0).find_map(|field| {
                    field
                        .strip_prefix(b"M")
                        .map(|text| std::str::from_utf8(text).unwrap())
                })
            })
            .expect("native quota diagnostic");
        let (requested, remaining) = message
            .strip_prefix("ordered scratch run requires ")
            .and_then(|text| text.split_once(" bytes with "))
            .unwrap_or_else(|| panic!("expected a native disk quota refusal, got {message:?}"));
        let (reserved, limit) = remaining
            .strip_suffix(" bytes reserved")
            .and_then(|text| text.split_once(" of "))
            .expect("live bytes and owner disk limit");
        let requested: u64 = requested.parse().unwrap();
        assert_eq!(reserved.parse::<u64>().unwrap(), live_bytes);
        assert_eq!(limit.parse::<u64>().unwrap(), OWNER_DISK_QUOTA);
        assert!(requested > OWNER_DISK_QUOTA - live_bytes);
    }

    async fn close_statement(self, client: &mut Client) {
        if matches!(self, Self::UnnamedExtended) {
            // Sync ends the failed execution. Close releases the separate
            // prepared-statement charge before sampling spill cleanup.
            client.send(b'C', b"S\0").await;
            client.send(b'S', &[]).await;
            assert_eq!(
                client.through_ready().await,
                [(b'3', vec![]), (b'Z', b"I".to_vec())]
            );
        }
    }
}

/// Refs #1674.
#[test]
fn should_retire_two_key_scratch_after_a_native_disk_quota_refusal() {
    run_test(async {
        for protocol in [TwoKeyProtocol::Simple, TwoKeyProtocol::UnnamedExtended] {
            // Arrange
            let mut config = Server::config(None);
            config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(SHARED_QUERY_BUDGET);
            config.limits.execution_result_cache_enabled =
                crate::config::ExecutionResultCacheEnabled::disabled();
            let limits = config.limits.pgwire_sort_spill.as_mut().unwrap();
            limits.disk_bytes = NonZeroU64::new(OWNER_DISK_QUOTA).unwrap();
            let native_memory = limits.memory_bytes.get();
            let io = ScratchIo::default();
            let server = Server::bind_with(config, |directory, config| {
                open_local(directory, config, io.clone())
            })
            .await;
            let mut client = server.connect().await;
            client.simple(TWO_KEY_QUERY).await;
            let expected = client.through_ready().await;
            assert_complete(&expected, b"SELECT 24\0");
            assert_eq!(
                expected.iter().filter(|frame| frame.0 == b'D').count(),
                super::ROWS
            );
            let runtime = server.cassie.runtime();
            let baseline = runtime.shared_query_memory_bytes_for_sort_test();
            let mut gate = io.arm();
            let pressure = refuse_next_local_sort_workspace(&server.cassie);

            // Act
            protocol.send(&mut client).await;
            let run = phase("first physical two-key write", gate.write_started()).await;
            let written = run.metadata().unwrap().len();
            let staging_bytes = runtime.shared_query_memory_bytes_for_sort_test();
            let slot_held_while_staging = runtime.try_acquire_pgwire_sort_spill().is_err();
            gate.release_write();

            let owner = phase("unlink after disk quota failure", gate.unlink_started()).await;
            let complete_run = run.metadata().unwrap().len();
            let live_bytes = owner_run_bytes(&owner);
            let retiring_bytes = runtime.shared_query_memory_bytes_for_sort_test();
            let slot_held_while_retiring = runtime.try_acquire_pgwire_sort_spill().is_err();
            gate.release_unlink();
            let refused = phase("two-key disk quota response", client.through_ready()).await;
            drop(pressure);

            // Assert
            assert_eq!(run.parent(), Some(owner.as_path()));
            assert!(0 < written && written < complete_run);
            assert!((complete_run..=OWNER_DISK_QUOTA).contains(&live_bytes));
            assert!(slot_held_while_staging);
            assert!(slot_held_while_retiring);
            let live_memory = baseline + native_memory..=SHARED_QUERY_BUDGET;
            assert!(live_memory.contains(&staging_bytes));
            assert!(live_memory.contains(&retiring_bytes));
            protocol.assert_refused(&refused, live_bytes);
            assert!(!owner.exists());
            assert_eq!(server.run_count(), 0);
            assert!(runtime.try_acquire_pgwire_sort_spill().unwrap().is_some());
            protocol.close_statement(&mut client).await;
            assert_eq!(runtime.shared_query_memory_bytes_for_sort_test(), baseline);
            client.simple(TWO_KEY_QUERY).await;
            assert_eq!(client.through_ready().await, expected);
            assert_eq!(server.run_count(), 0);
            server.stop().await;
        }
    });
}

async fn isolated_two_key_server(io: ScratchIo) -> Server {
    let mut config = Server::config(None);
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(SHARED_QUERY_BUDGET);
    // Keep durable plan promotion and feedback out of the WAL observation.
    config.limits.operator_feedback_enabled = false;
    config.limits.cf2_plan_ttl_seconds = 0;
    config.limits.cf2_plan_candidate_ttl_seconds = 0;
    Server::bind_with(config, |directory, config| {
        open_local(directory, config, io)
    })
    .await
}

fn wal_position(server: &Server) -> (u64, u64) {
    let metrics = server.cassie.midge.native_durability_metrics().unwrap();
    (metrics.wal_append_count, metrics.current_sequence)
}

/// Refs #1674.
#[test]
fn should_finish_two_key_scratch_without_publishing_to_wal() {
    run_test(async {
        let io = ScratchIo::default();
        let server = isolated_two_key_server(io.clone()).await;
        let mut client = server.connect().await;
        server
            .cassie
            .midge
            .flush_data_family_for_collection("event_sort")
            .unwrap();

        for protocol in [TwoKeyProtocol::Simple, TwoKeyProtocol::UnnamedExtended] {
            // Arrange
            let runtime = server.cassie.runtime();
            let initial_memory = runtime.shared_query_memory_bytes_for_sort_test();
            let native_memory = runtime
                .limits()
                .pgwire_sort_spill
                .unwrap()
                .memory_bytes
                .get();
            let baseline = wal_position(&server);
            assert_eq!(io.take_counts(), ScratchIoCounts::default());
            protocol.send(&mut client).await;
            let fitting = client.through_ready().await;
            protocol.close_statement(&mut client).await;
            let after_fit = wal_position(&server);
            let fitting_io = io.take_counts();
            let mut gate = io.arm();
            let pressure = refuse_next_local_sort_workspace(&server.cassie);

            // Act
            protocol.send(&mut client).await;
            let run = phase("successful two-key physical write", gate.write_started()).await;
            let written = run.metadata().unwrap().len();
            let staging_memory = runtime.shared_query_memory_bytes_for_sort_test();
            gate.release_write();
            let owner = phase("successful two-key retirement", gate.unlink_started()).await;
            let retiring_memory = runtime.shared_query_memory_bytes_for_sort_test();
            gate.release_unlink();
            let spilled = phase("completed two-key response", client.through_ready()).await;
            drop(pressure);
            protocol.close_statement(&mut client).await;
            let after_spill = wal_position(&server);
            let spill_io = io.take_counts();

            // Assert
            assert_complete(&fitting, b"SELECT 24\0");
            assert_eq!(super::rows(&fitting).len(), super::ROWS);
            assert_eq!(spilled, fitting);
            assert_eq!(run.parent(), Some(owner.as_path()));
            assert!(written > 0);
            assert!(!owner.exists());
            assert_eq!(server.run_count(), 0);
            assert_eq!(after_fit, baseline);
            assert_eq!(after_spill, baseline);
            assert_eq!(fitting_io, ScratchIoCounts::default());
            assert!(spill_io.writes > 0 && spill_io.reads > 0);
            assert!(spill_io.written_bytes >= written);
            assert_eq!(spill_io.read_bytes, spill_io.written_bytes);
            assert_eq!(spill_io.nonsequential, 0);
            let admitted = initial_memory + native_memory..=SHARED_QUERY_BUDGET;
            assert!(admitted.contains(&staging_memory));
            assert!(admitted.contains(&retiring_memory));
            assert_eq!(
                runtime.shared_query_memory_bytes_for_sort_test(),
                initial_memory
            );
        }
        server.stop().await;
    });
}

/// Refs #1674.
#[test]
fn should_cancel_two_key_scratch_without_emitting_rows() {
    run_test(async {
        let io = ScratchIo::default();
        let server = isolated_two_key_server(io.clone()).await;
        let mut client = server.connect().await;
        let mut observer = server.connect().await;
        let runtime = server.cassie.runtime();

        for protocol in [TwoKeyProtocol::Simple, TwoKeyProtocol::UnnamedExtended] {
            // Arrange
            let initial_memory = runtime.shared_query_memory_bytes_for_sort_test();
            let native_memory = runtime
                .limits()
                .pgwire_sort_spill
                .unwrap()
                .memory_bytes
                .get();
            let mut gate = io.arm();
            let pressure = refuse_next_local_sort_workspace(&server.cassie);

            // Act
            protocol.send(&mut client).await;
            let run = phase("canceled two-key physical write", gate.write_started()).await;
            let mut native = NativeCancelProbe::install();
            phase("authenticated CancelRequest", client.cancel(server.address)).await;
            phase("native cancellation flag", native.requested()).await;
            drop(native);
            let independent = phase("independent SELECT 1", async {
                observer.simple(b"SELECT 1\0").await;
                observer.through_ready().await
            })
            .await;
            let slot_held_during_write = runtime.try_acquire_pgwire_sort_spill().is_err();
            gate.release_write();
            let owner = phase("canceled two-key retirement", gate.unlink_started()).await;
            let slot_held_during_unlink = runtime.try_acquire_pgwire_sort_spill().is_err();
            let retiring_memory = runtime.shared_query_memory_bytes_for_sort_test();
            gate.release_unlink();
            let canceled = phase("canceled two-key response", client.through_ready()).await;
            drop(pressure);

            // Assert
            assert_eq!(run.parent(), Some(owner.as_path()));
            assert_row(&independent, b'1');
            assert!(slot_held_during_write);
            assert!(slot_held_during_unlink);
            protocol.assert_failed(&canceled, b"C57014");
            assert!(!owner.exists());
            assert_eq!(server.run_count(), 0);
            assert!(runtime.try_acquire_pgwire_sort_spill().unwrap().is_some());
            protocol.close_statement(&mut client).await;
            let admitted = initial_memory + native_memory..=SHARED_QUERY_BUDGET;
            assert!(admitted.contains(&retiring_memory));
            assert_eq!(
                runtime.shared_query_memory_bytes_for_sort_test(),
                initial_memory
            );
        }
        server.stop().await;
    });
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
