//! `COPY` into explicit row ids and `ENFORCE RETENTION` wait for the owner of a
//! row like any other write: without a query worker or a catalog lock (#2103).

use super::support_pgwire as wire;
use super::support_waiting_sessions::{limited_cassie, reaches, WaitingSession};
use cassie::app::Cassie;
use std::future::Future;
use std::net::SocketAddr;

const SETUP: [&str; 5] = [
    "CREATE TABLE ev (k INT, v INT, ts TIMESTAMP)",
    "CREATE RETENTION POLICY keep ON ev USING ts RETAIN FOR '30 days'",
    "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-06-02T00:00:00Z'",
    "BEGIN",
    "UPDATE ev SET v = 1 WHERE k = 1",
];

/// The writes that run into the open update of the row with `k = 1`.
#[derive(Clone, Copy, Debug)]
enum Write {
    /// A `COPY` with a `WHERE` clause holds a query worker.
    FilteredCopy,
    Copy,
    Retention,
    ScheduledRetention,
}

const WRITES: [Write; 4] = [
    Write::FilteredCopy,
    Write::Copy,
    Write::Retention,
    Write::ScheduledRetention,
];

impl Write {
    fn frames(self) -> Vec<Vec<u8>> {
        match self {
            Self::FilteredCopy => {
                copy_frames("COPY ev (_id, k, v) FROM STDIN WHERE k > 0", b"r1\t1\t50\n")
            }
            Self::Copy => copy_frames("COPY ev (_id, k, v) FROM STDIN", b"r1\t1\t50\n"),
            Self::Retention => vec![wire::simple_query_frame(
                "ENFORCE RETENTION POLICY keep AT '2026-06-02T00:00:00Z'",
            )],
            Self::ScheduledRetention => vec![wire::simple_query_frame(
                "ENFORCE RETENTION POLICY keep DUE AT '2026-06-02T00:00:00Z'",
            )],
        }
    }

    /// `v` of every row once the write is done.
    fn stored(self) -> Vec<Option<String>> {
        match self {
            Self::FilteredCopy | Self::Copy => vec![Some("50".to_owned())],
            Self::Retention | Self::ScheduledRetention => Vec::new(),
        }
    }
}

fn copy_frames(sql: &str, rows: &[u8]) -> Vec<Vec<u8>> {
    vec![
        wire::simple_query_frame(sql),
        wire::copy_data_frame(rows),
        wire::copy_done_frame(),
    ]
}

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime")
        .block_on(scenario)
}

/// An open update of row `r1`, on a server with one query worker, and a write
/// that waits for it.
struct Contention {
    cassie: Cassie,
    addr: SocketAddr,
    owner: WaitingSession,
    waiter: WaitingSession,
}

impl Contention {
    async fn start(write: Write) -> Self {
        let cassie = limited_cassie(1);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut owner = WaitingSession::connect(addr).await;
        let loaded = copy_frames(
            "COPY ev (_id, k, v, ts) FROM STDIN",
            b"r1\t1\t0\t2026-01-01T00:00:00Z\n",
        );
        let [table, policy, schedule, begin, update] = SETUP.map(wire::simple_query_frame);
        for frames in [
            vec![table],
            loaded,
            vec![policy],
            vec![schedule],
            vec![begin],
            vec![update],
        ] {
            owner.send(frames).await;
            assert_eq!(wire::error_code(&owner.answer().await), None);
        }
        let mut waiter = WaitingSession::connect(addr).await;
        waiter.send(write.frames()).await;
        let contention = Self {
            cassie,
            addr,
            owner,
            waiter,
        };
        assert!(contention.waiters_reach(1).await, "{write:?} must wait");
        contention
    }

    async fn waiters_reach(&self, count: u64) -> bool {
        reaches(|| self.cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(count))
            .await
    }

    async fn stored(&self) -> Vec<Option<String>> {
        let mut reader = WaitingSession::connect(self.addr).await;
        values(&reader.run("SELECT v FROM ev").await)
    }
}

fn values(frames: &[(u8, Vec<u8>)]) -> Vec<Option<String>> {
    wire::data_rows(frames).into_iter().flatten().collect()
}

#[test]
fn should_let_the_owner_publish_a_table_while_a_copy_or_retention_waits() {
    // Arrange
    let scenario = |write: Write| async move {
        let mut contention = Contention::start(write).await;
        let mut replies = Vec::new();
        for sql in ["CREATE TABLE added (id INT)", "COMMIT"] {
            replies.push(wire::error_code(&contention.owner.run(sql).await));
        }
        replies.push(wire::error_code(&contention.waiter.answer().await));
        (replies, contention.stored().await)
    };

    // Act
    let outcomes = WRITES.map(|write| run(scenario(write)));

    // Assert
    let expected = WRITES.map(|write| (vec![None; 3], write.stored()));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_leave_no_claim_of_a_copy_or_retention_whose_wait_was_canceled() {
    // Arrange
    let scenario = |write: Write| async move {
        let mut contention = Contention::start(write).await;
        let canceled = wire::error_code(&contention.waiter.cancel().await);
        let retired = contention.waiters_reach(0).await;
        let ended = wire::error_code(&contention.owner.run("COMMIT").await);
        (canceled, retired, ended, contention.stored().await)
    };

    // Act
    let outcomes = WRITES.map(|write| run(scenario(write)));

    // Assert
    let updated = vec![Some("1".to_owned())];
    let expected = WRITES.map(|_| (Some("57014".to_owned()), true, None, updated.clone()));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_leave_no_claim_of_a_copy_or_retention_whose_client_went_away() {
    // Arrange
    let scenario = |write: Write| async move {
        let contention = Contention::start(write).await;
        let Contention {
            cassie,
            addr,
            mut owner,
            waiter,
        } = contention;
        drop(waiter);
        let retired =
            reaches(|| cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(0))
                .await;
        let ended = wire::error_code(&owner.run("COMMIT").await);
        let mut reader = WaitingSession::connect(addr).await;
        (
            retired,
            ended,
            values(&reader.run("SELECT v FROM ev").await),
        )
    };

    // Act
    let outcomes = WRITES.map(|write| run(scenario(write)));

    // Assert
    let updated = vec![Some("1".to_owned())];
    let expected = WRITES.map(|_| (true, None, updated.clone()));
    assert_eq!(outcomes, expected);
}
