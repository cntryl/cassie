//! Parse waits for a running index build off the network threads, so that two
//! waiting sessions do not stop a server with two of them (#2075).

use super::support_pgwire as wire;
use super::support_waiting_sessions::{answered, limited_cassie, reaches, WaitingSession};
use cassie::app::Cassie;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

const BUILD: &str = "CREATE INDEX built_v ON built (v)";
const READ: &str = "SELECT v FROM probed WHERE id = $1";
/// Ends a paused build when the test fails before it resumes the build.
const BUILD_LIMIT: Duration = Duration::from_secs(30);

/// A server on two network threads. The sessions run on another runtime, so
/// that a stalled server cannot stall the test.
struct Server {
    cassie: Cassie,
    pgwire: SocketAddr,
    rest: SocketAddr,
    clients: tokio::runtime::Runtime,
    _network: tokio::runtime::Runtime,
}

impl Server {
    fn start() -> Self {
        let cassie = limited_cassie(4);
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE built (id INT PRIMARY KEY, v INT)",
            "INSERT INTO built VALUES (1, 1)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }
        let network = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("network runtime");
        let (pgwire, rest) = network.block_on(async {
            let pgwire = wire::spawn_server(cassie.clone()).await.addr;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind REST");
            let rest = listener.local_addr().expect("REST address");
            tokio::spawn(cassie::rest::router::run_with_listener(
                listener,
                cassie.clone(),
            ));
            (pgwire, rest)
        });
        let clients = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("client runtime");
        let server = Self {
            cassie,
            pgwire,
            rest,
            clients,
            _network: network,
        };
        server.run(async {
            let mut session = server.session().await;
            for sql in [
                "CREATE TABLE probed (id INT PRIMARY KEY, v INT)",
                "INSERT INTO probed VALUES (1, 41)",
            ] {
                assert_eq!(wire::error_code(&session.run(sql).await), None, "{sql}");
            }
        });
        server
    }

    fn run<Output>(&self, scenario: impl Future<Output = Output>) -> Output {
        self.clients.block_on(scenario)
    }

    async fn session(&self) -> WaitingSession {
        WaitingSession::connect(self.pgwire).await
    }

    /// Starts an index build and returns while it is paused inside `put_index`.
    fn pause_build(&self) -> PausedBuild {
        let cassie = self.cassie.clone();
        let (entered, paused) = mpsc::channel();
        let (resume, resumed) = mpsc::channel::<()>();
        let build = std::thread::spawn(move || {
            Midge::observe_next_index_journal_check_for_test(move || {
                entered.send(()).expect("report the paused build");
                let _ = resumed.recv_timeout(BUILD_LIMIT);
            });
            let session = cassie.create_session("root", None);
            session.begin_implicit_transaction_for_operation(None)?;
            cassie
                .execute_pgwire_sql_with_cancellation(
                    &session,
                    (BUILD, BUILD),
                    &QueryCancellationHandle::new(),
                )
                .map(|_| ())
        });
        paused
            .recv_timeout(BUILD_LIMIT)
            .expect("the build must reach put_index");
        PausedBuild { resume, build }
    }

    fn parsed(&self) -> u64 {
        self.cassie.metrics()["runtime"]["sql_parse_total"]
            .as_u64()
            .expect("parsed statements")
    }

    /// Bind messages that the server began to plan, which needs the catalog.
    fn planned_binds(&self) -> u64 {
        self.cassie.metrics()["pgwire"]["blocking_started_total"]["pgwire_bind_plan"]
            .as_u64()
            .unwrap_or(0)
    }

    /// Two sessions whose Parse message has reached the server.
    async fn waiting_parses(&self) -> [WaitingSession; 2] {
        let mut sessions = [self.session().await, self.session().await];
        let before = self.parsed();
        for session in &mut sessions {
            session
                .send(vec![wire::parse_frame("read", READ), wire::sync_frame()])
                .await;
        }
        assert!(
            reaches(|| self.parsed() >= before + 2).await,
            "both Parse messages must reach the server"
        );
        sessions
    }

    async fn livez(&self) -> u16 {
        answered(
            "/livez",
            reqwest::Client::new()
                .get(format!("http://{}/livez", self.rest))
                .send(),
        )
        .await
        .expect("livez")
        .status()
        .as_u16()
    }
}

struct PausedBuild {
    resume: mpsc::Sender<()>,
    build: JoinHandle<Result<(), CassieError>>,
}

impl PausedBuild {
    fn finish(self) {
        self.resume.send(()).expect("resume the build");
        self.build
            .join()
            .expect("build thread")
            .expect("index build");
    }
}

fn tags(frames: &[(u8, Vec<u8>)]) -> Vec<u8> {
    frames.iter().map(|(tag, _)| *tag).collect()
}

fn execute_read() -> Vec<Vec<u8>> {
    vec![
        wire::bind_frame("", "read", &["1"]),
        wire::describe_portal_frame(""),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]
}

#[test]
fn should_serve_other_clients_while_two_parses_wait_for_an_index_build() {
    // Arrange
    let server = Server::start();
    let build = server.pause_build();
    let mut parses = server.run(server.waiting_parses());

    // Act
    let (alive, canceled) = server.run(async {
        let alive = server.livez().await;
        drop(server.session().await);
        (alive, wire::error_code(&parses[0].cancel().await))
    });
    let building = !build.build.is_finished();
    build.finish();
    let (resumed, read) = server.run(async {
        let resumed = tags(&parses[1].answer().await);
        parses[1].send(execute_read()).await;
        (resumed, wire::data_rows(&parses[1].answer().await))
    });

    // Assert
    assert_eq!(alive, 200);
    assert_eq!(canceled, Some("57014".to_owned()));
    assert!(building, "the build must still hold the catalog");
    assert_eq!(resumed, b"1Z");
    assert_eq!(read, vec![vec![Some("41".to_owned())]]);
}

#[test]
fn should_end_a_waiting_parse_at_its_statement_timeout() {
    // Arrange
    let server = Server::start();
    let mut session = server.run(async {
        let mut session = server.session().await;
        let set = session.run("SET statement_timeout = 100").await;
        assert_eq!(wire::error_code(&set), None);
        session
    });
    let build = server.pause_build();

    // Act
    let timed_out = server.run(async {
        session
            .send(vec![wire::parse_frame("read", READ), wire::sync_frame()])
            .await;
        wire::error_code(&session.answer().await)
    });
    let building = !build.build.is_finished();
    build.finish();
    let retried = server.run(async {
        session
            .send(vec![wire::parse_frame("read", READ), wire::sync_frame()])
            .await;
        tags(&session.answer().await)
    });

    // Assert
    assert_eq!(timed_out, Some("57014".to_owned()));
    assert!(building, "the build must still hold the catalog");
    assert_eq!(retried, b"1Z");
}

#[test]
fn should_answer_a_prepared_read_sent_during_an_index_build() {
    // Arrange
    let server = Server::start();
    let mut sessions = server.run(async {
        let mut sessions = server.waiting_parses().await;
        for session in &mut sessions {
            assert_eq!(tags(&session.answer().await), b"1Z");
        }
        sessions
    });
    let before = server.planned_binds();
    let build = server.pause_build();

    // Act
    let (bound, alive) = server.run(async {
        for session in &mut sessions {
            session.send(execute_read()).await;
        }
        let bound = reaches(|| server.planned_binds() >= before + 2).await;
        (bound, server.livez().await)
    });
    let building = !build.build.is_finished();
    build.finish();
    let answers = server.run(async {
        let [first, second] = &mut sessions;
        [first.answer().await, second.answer().await]
    });

    // Assert
    assert!(bound, "both Bind messages must reach the server");
    assert!(building, "the build must still hold the catalog");
    assert_eq!(alive, 200);
    for answer in answers {
        assert_eq!(tags(&answer), b"2TDCZ");
        assert_eq!(wire::data_rows(&answer), [[Some("41".to_owned())]]);
    }
}
