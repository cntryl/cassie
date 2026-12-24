//! A session that waits for another transaction gives its query worker back, so
//! that the owner can go on (#2069).

use super::support_pgwire as wire;
use super::support_pgwire_cancel_session::scalar;
use super::support_waiting_sessions::{limited_cassie, reaches, WaitingSession};
use cassie::app::Cassie;
use std::future::Future;
use std::net::SocketAddr;

const BUMP: &str = "UPDATE held SET v = v + 1 WHERE id = 1";
const BUMP_OTHER: &str = "UPDATE other SET v = v + 1 WHERE id = 1";
const TAKE_KEY: &str = "INSERT INTO held VALUES (7, 1)";
const INSERT_KEY: &str = "INSERT INTO held VALUES (7, 5)";
const DOMAIN_KEY: &str = "INSERT INTO priced VALUES (7, -5)";
const UPSERT_KEY: &str = "INSERT INTO held VALUES (7, 5) \
     ON CONFLICT (id) DO UPDATE SET v = held.v + excluded.v";

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime")
        .block_on(scenario)
}

/// One open transaction, the owner, and the sessions that run into it.
struct Contention {
    cassie: Cassie,
    addr: SocketAddr,
    owner: WaitingSession,
}

impl Contention {
    /// Starts a server and lets the owner open a transaction with `write`.
    async fn start(max_query_workers: usize, write: &str) -> Self {
        let cassie = limited_cassie(max_query_workers);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let owner = WaitingSession::connect(addr).await;
        let mut contention = Self {
            cassie,
            addr,
            owner,
        };
        contention
            .owner_runs(&[
                "CREATE TABLE held (id INT PRIMARY KEY, v INT NOT NULL)",
                "CREATE TABLE other (id INT PRIMARY KEY, v INT NOT NULL)",
                "INSERT INTO held VALUES (1, 0)",
                "INSERT INTO other VALUES (1, 0)",
                "BEGIN",
                write,
            ])
            .await;
        contention
    }

    /// Lets the owner hold key 7 of `held` and of `priced`, a table with a
    /// domain column.
    async fn start_with_domain() -> Self {
        let mut contention = Self::start(1, TAKE_KEY).await;
        contention
            .owner_runs(&[
                "ROLLBACK",
                "CREATE DOMAIN amount AS INT CHECK (VALUE > -100)",
                "CREATE TABLE priced (id INT PRIMARY KEY, v amount)",
                "BEGIN",
                TAKE_KEY,
                "INSERT INTO priced VALUES (7, 1)",
            ])
            .await;
        contention
    }

    /// Runs `insert` into a key of the owner, publishes `change` during its
    /// wait and ends the owner. Returns the reply and the stored values.
    async fn change_during_wait(
        mut self,
        insert: &str,
        change: &str,
    ) -> (Option<String>, [Option<String>; 2]) {
        let mut waiter = self.blocked(insert, 1).await;
        let changed = self.session().await.run(change).await;
        assert_eq!(wire::error_code(&changed), None, "{change}");
        self.owner_runs(&["ROLLBACK"]).await;
        let reply = wire::error_code(&waiter.answer().await);
        let stored = [
            scalar(&self.owner.run("SELECT v FROM held WHERE id = 7").await),
            scalar(&self.owner.run("SELECT v FROM priced").await),
        ];
        (reply, stored)
    }

    async fn owner_runs(&mut self, statements: &[&str]) {
        for sql in statements {
            let frames = self.owner.run(sql).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
    }

    async fn session(&self) -> WaitingSession {
        WaitingSession::connect(self.addr).await
    }

    /// Sends `sql` and returns once `waiting` sessions wait for a transaction.
    async fn block(&self, session: &mut WaitingSession, sql: &str, waiting: u64) {
        session.send(vec![wire::simple_query_frame(sql)]).await;
        let blocked = reaches(|| {
            self.cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(waiting)
        });
        assert!(blocked.await, "{waiting} sessions must wait: {sql}");
    }

    async fn blocked(&self, sql: &str, waiting: u64) -> WaitingSession {
        let mut session = self.session().await;
        self.block(&mut session, sql, waiting).await;
        session
    }

    /// `v` of row `id` of `held` and of the only row of `other`.
    async fn values(&mut self, id: i32) -> [Option<String>; 2] {
        let held = format!("SELECT v FROM held WHERE id = {id}");
        [
            scalar(&self.owner.run(&held).await),
            scalar(&self.owner.run("SELECT v FROM other").await),
        ]
    }
}

fn values(held: &str, other: &str) -> [Option<String>; 2] {
    [held, other].map(|value| Some(value.to_owned()))
}

#[test]
fn should_let_the_owner_finish_while_a_session_waits_for_its_row() {
    // Arrange
    let waiting = [
        BUMP,
        "WITH bumped AS (UPDATE held SET v = v + 1 WHERE id = 1 RETURNING v) \
         SELECT v FROM bumped",
    ];

    // Act
    let outcomes = waiting.map(|sql| {
        run(async {
            let mut contention = Contention::start(1, BUMP).await;
            let mut waiter = contention.blocked(sql, 1).await;
            contention.owner_runs(&[BUMP_OTHER, "COMMIT"]).await;
            let reply = wire::error_code(&waiter.answer().await);
            (reply, contention.values(1).await)
        })
    });

    // Assert
    for (sql, outcome) in waiting.iter().zip(outcomes) {
        assert_eq!(outcome, (None, values("2", "1")), "{sql}");
    }
}

#[test]
fn should_let_the_owner_finish_while_more_sessions_wait_than_workers_exist() {
    // Arrange
    let workers = [1, 2];

    // Act
    let outcomes = workers.map(|workers| {
        run(async {
            let mut contention = Contention::start(workers, BUMP).await;
            let mut waiters = Vec::new();
            for waiting in 1..=4 {
                waiters.push(contention.blocked(BUMP, waiting).await);
            }
            contention.owner_runs(&[BUMP_OTHER, "COMMIT"]).await;
            contention.owner_runs(&[BUMP_OTHER]).await;
            let mut reply = Vec::new();
            for waiter in &mut waiters {
                reply.push(wire::error_code(&waiter.answer().await));
            }
            (reply, contention.values(1).await)
        })
    });

    // Assert
    for (workers, outcome) in workers.iter().zip(outcomes) {
        assert_eq!(
            outcome,
            (vec![None; 4], values("5", "2")),
            "{workers} workers"
        );
    }
}

#[test]
fn should_answer_an_unrelated_read_while_sessions_wait_for_a_row() {
    // Arrange
    let scenario = async {
        let mut contention = Contention::start(1, BUMP).await;
        let mut first = contention.blocked(BUMP, 1).await;
        let mut second = contention.blocked(BUMP, 2).await;
        let mut reader = contention.session().await;
        let read = scalar(&reader.run("SELECT v FROM other").await);
        contention.owner_runs(&["COMMIT"]).await;
        let reply = [first.answer().await, second.answer().await];
        (read, reply.map(|frames| wire::error_code(&frames)))
    };

    // Act
    let (read, reply) = run(scenario);

    // Assert
    assert_eq!(read, Some("0".to_owned()));
    assert_eq!(reply, [None, None]);
}

#[test]
fn should_let_the_owner_finish_while_a_session_waits_for_its_unique_key() {
    // Arrange
    let cases = [
        (INSERT_KEY, "COMMIT", Some("23505"), "1"),
        (INSERT_KEY, "ROLLBACK", None, "5"),
        (UPSERT_KEY, "COMMIT", None, "6"),
        (UPSERT_KEY, "ROLLBACK", None, "5"),
    ];

    // Act
    let outcomes = cases.map(|(sql, end, _, _)| {
        run(async {
            let mut contention = Contention::start(1, TAKE_KEY).await;
            let mut waiter = contention.blocked(sql, 1).await;
            contention.owner_runs(&["SELECT v FROM other", end]).await;
            let reply = wire::error_code(&waiter.answer().await);
            (reply, contention.values(7).await)
        })
    });

    // Assert
    for ((sql, end, reply, held), outcome) in cases.into_iter().zip(outcomes) {
        let expected = (reply.map(str::to_owned), values(held, "0"));
        assert_eq!(outcome, expected, "{sql}; {end}");
    }
}

#[test]
fn should_let_the_owner_publish_a_table_while_a_session_waits() {
    // Arrange
    let cases = [
        (BUMP, BUMP, 1, None, "2"),
        (TAKE_KEY, INSERT_KEY, 7, Some("23505"), "1"),
    ];
    let workers = [1, 2];

    // Act
    let outcomes = workers.map(|workers| {
        cases.map(|(write, sql, id, _, _)| {
            run(async {
                let mut contention = Contention::start(workers, write).await;
                let mut waiter = contention.blocked(sql, 1).await;
                contention
                    .owner_runs(&["CREATE TABLE added (id INT)", "COMMIT"])
                    .await;
                let reply = wire::error_code(&waiter.answer().await);
                (reply, contention.values(id).await)
            })
        })
    });

    // Assert
    for (workers, outcomes) in workers.iter().zip(outcomes) {
        for ((_, sql, _, reply, held), outcome) in cases.iter().zip(outcomes) {
            let expected = (reply.map(str::to_owned), values(held, "0"));
            assert_eq!(outcome, expected, "{workers} workers: {sql}");
        }
    }
}

#[test]
fn should_finish_a_waiting_insert_beside_an_unrelated_schema_change() {
    // Arrange
    let cases = [
        (DOMAIN_KEY, [None, Some("-5")]),
        (
            "INSERT INTO held VALUES (7, 5) RETURNING EXISTS (SELECT 1 FROM other)",
            [Some("5"), None],
        ),
    ];

    // Act
    let outcomes = cases.map(|(insert, _)| {
        run(async {
            let contention = Contention::start_with_domain().await;
            contention
                .change_during_wait(insert, "CREATE TABLE added (id INT)")
                .await
        })
    });

    // Assert
    for ((insert, stored), outcome) in cases.into_iter().zip(outcomes) {
        let expected = (None::<String>, stored.map(|value| value.map(str::to_owned)));
        assert_eq!(outcome, expected, "{insert}");
    }
}

#[test]
fn should_refuse_a_waiting_insert_whose_table_or_domain_changed() {
    // Arrange
    let cases = [
        (INSERT_KEY, "ALTER TABLE held ADD COLUMN added INT"),
        (
            DOMAIN_KEY,
            "ALTER DOMAIN amount ADD CONSTRAINT positive CHECK (VALUE > 0)",
        ),
        (
            INSERT_KEY,
            "ALTER TABLE held ADD CONSTRAINT small CHECK (v < 5)",
        ),
    ];

    // Act
    let outcomes = cases.map(|(insert, change)| {
        run(async {
            let contention = Contention::start_with_domain().await;
            contention.change_during_wait(insert, change).await
        })
    });

    // Assert
    for ((_, change), (reply, stored)) in cases.into_iter().zip(outcomes) {
        assert_eq!(reply.as_deref(), Some("40001"), "{change}");
        assert_eq!(stored, [None, None], "{change}");
    }
}

#[test]
fn should_finish_a_chain_of_waiting_transactions_on_one_worker() {
    // Arrange
    let scenario = async {
        let mut contention = Contention::start(1, BUMP).await;
        let mut middle = contention.session().await;
        for sql in ["BEGIN", BUMP_OTHER] {
            assert_eq!(wire::error_code(&middle.run(sql).await), None, "{sql}");
        }
        contention.block(&mut middle, BUMP, 1).await;
        let mut last = contention.blocked(BUMP_OTHER, 2).await;
        contention.owner_runs(&["COMMIT"]).await;
        let middle_waited = wire::error_code(&middle.answer().await);
        for sql in [BUMP, "COMMIT"] {
            assert_eq!(wire::error_code(&middle.run(sql).await), None, "{sql}");
        }
        let last_waited = wire::error_code(&last.answer().await);
        (middle_waited, last_waited, contention.values(1).await)
    };

    // Act
    let (middle_waited, last_waited, stored) = run(scenario);

    // Assert
    assert_eq!(middle_waited, None);
    assert_eq!(last_waited, None);
    assert_eq!(stored, values("3", "2"));
}

#[test]
fn should_report_a_deadlock_of_two_transactions_on_one_worker() {
    // Arrange
    let scenario = async {
        let mut contention = Contention::start(1, BUMP).await;
        let mut waiter = contention.session().await;
        for sql in ["BEGIN", BUMP_OTHER] {
            assert_eq!(wire::error_code(&waiter.run(sql).await), None, "{sql}");
        }
        contention.block(&mut waiter, BUMP, 1).await;
        let refused = wire::error_code(&contention.owner.run(BUMP_OTHER).await);
        contention.owner_runs(&["ROLLBACK"]).await;
        let reply = wire::error_code(&waiter.answer().await);
        assert_eq!(wire::error_code(&waiter.run("COMMIT").await), None);
        (refused, reply, contention.values(1).await)
    };

    // Act
    let (refused, reply, stored) = run(scenario);

    // Assert
    assert_eq!(refused.as_deref(), Some("40P01"));
    assert_eq!(reply, None);
    assert_eq!(stored, values("1", "1"));
}

#[test]
fn should_keep_the_worker_usable_after_canceling_a_waiting_session() {
    // Arrange
    let scenario = async {
        let mut contention = Contention::start(1, BUMP).await;
        let mut waiter = contention.blocked(BUMP, 1).await;
        let canceled = wire::error_code(&waiter.cancel().await);
        contention.owner_runs(&[BUMP_OTHER, "COMMIT"]).await;
        (canceled, contention.values(1).await)
    };

    // Act
    let (canceled, stored) = run(scenario);

    // Assert
    assert_eq!(canceled.as_deref(), Some("57014"));
    assert_eq!(stored, values("1", "1"));
}

#[test]
fn should_end_a_waiting_session_at_its_statement_timeout() {
    // Arrange
    let scenario = async {
        let mut contention = Contention::start(1, BUMP).await;
        let mut waiter = contention.session().await;
        let set = waiter.run("SET statement_timeout = 100").await;
        assert_eq!(wire::error_code(&set), None);
        let timed_out = wire::error_code(&waiter.run(BUMP).await);
        contention.owner_runs(&[BUMP_OTHER, "COMMIT"]).await;
        (timed_out, contention.values(1).await)
    };

    // Act
    let (timed_out, stored) = run(scenario);

    // Assert
    assert_eq!(timed_out.as_deref(), Some("57014"));
    assert_eq!(stored, values("1", "1"));
}
