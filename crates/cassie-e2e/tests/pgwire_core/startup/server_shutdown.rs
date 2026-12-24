//! What connected clients see when the server shuts down (#2065).

use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::support_pgwire as wire;

const HANG_GUARD: Duration = Duration::from_secs(20);

struct Server {
    cassie: Arc<Cassie>,
    address: std::net::SocketAddr,
    shutdown: Arc<Shutdown>,
    task: tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>,
}

impl Server {
    async fn start() -> Self {
        let config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            ..CassieRuntimeConfig::default()
        };
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("Cassie"));
        cassie.startup().expect("startup");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let shutdown = Arc::new(Shutdown::new());
        let task = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config,
            Arc::clone(&shutdown),
        ));
        Self {
            cassie,
            address,
            shutdown,
            task,
        }
    }

    /// A session that has run `statements`.
    async fn session(&self, statements: &[&str]) -> TcpStream {
        let mut socket = TcpStream::connect(self.address).await.expect("connect");
        let (mut reader, mut writer) = socket.split();
        wire::complete_startup(&mut reader, &mut writer).await;
        for sql in statements {
            wire::write_frames(&mut writer, vec![wire::simple_query_frame(sql)]).await;
            let frames = wire::read_frames_until_ready_within(&mut reader, HANG_GUARD).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        socket
    }

    /// Shuts down, and returns what each of `sessions` still receives.
    async fn stop(self, sessions: Vec<TcpStream>) -> (Vec<Vec<u8>>, Arc<Cassie>) {
        self.shutdown.request();
        let mut received = Vec::new();
        for mut socket in sessions {
            let mut bytes = Vec::new();
            tokio::time::timeout(HANG_GUARD, socket.read_to_end(&mut bytes))
                .await
                .expect("the server closes the connection")
                .expect("the connection is closed, not reset");
            received.push(bytes);
        }
        tokio::time::timeout(HANG_GUARD, self.task)
            .await
            .expect("shutdown completes")
            .expect("server task")
            .expect("graceful shutdown");
        (received, self.cassie)
    }
}

fn run<Output>(scenario: impl std::future::Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario)
}

/// The severity, SQLSTATE and message of the only frame in `bytes`.
fn only_error(bytes: &[u8]) -> Option<[String; 3]> {
    let (&tag, rest) = bytes.split_first()?;
    let (length, payload) = rest.split_first_chunk::<4>()?;
    let complete = usize::try_from(i32::from_be_bytes(*length)).ok()? == payload.len() + 4;
    if tag != b'E' || !complete {
        return None;
    }
    let fields = wire::parse_error_fields(payload);
    let field = |kind| {
        let (_, value) = fields.iter().find(|(field, _)| *field == kind)?;
        Some(value.clone())
    };
    Some([field('S')?, field('C')?, field('M')?])
}

fn shutdown_error() -> [String; 3] {
    let message = "terminating connection due to administrator command";
    ["FATAL", "57P01", message].map(Into::into)
}

#[test]
fn should_tell_waiting_sessions_that_the_server_shuts_down() {
    // Arrange
    let (received, rows) = run(async {
        let server = Server::start().await;
        let idle = server
            .session(&["CREATE TABLE stopped (id INT PRIMARY KEY)"])
            .await;
        let in_transaction = server
            .session(&["BEGIN", "INSERT INTO stopped VALUES (1)"])
            .await;
        let mut half_sent = server.session(&[]).await;
        let frame = wire::simple_query_frame("INSERT INTO stopped VALUES (2)");
        half_sent
            .write_all(&frame[..frame.len() - 4])
            .await
            .expect("send the start of a message");

        // Act
        let (received, cassie) = server.stop(vec![idle, in_transaction, half_sent]).await;
        let session = cassie.create_session("root", None);
        let rows = cassie.execute_sql(&session, "SELECT id FROM stopped", vec![]);
        (received, rows.expect("read after shutdown").rows().len())
    });

    // Assert
    let errors = received.iter().map(|bytes| only_error(bytes));
    assert_eq!(errors.collect::<Vec<_>>(), vec![Some(shutdown_error()); 3]);
    assert_eq!(rows, 0);
}

#[test]
fn should_tell_a_client_that_sends_copy_data_that_the_server_shuts_down() {
    // Arrange
    let (received, rows) = run(async {
        let server = Server::start().await;
        let mut copying = server
            .session(&["CREATE TABLE copied (id INT PRIMARY KEY)"])
            .await;
        let copy = wire::simple_query_frame("COPY copied FROM STDIN");
        copying.write_all(&copy).await.expect("start the copy");
        let ready = wire::read_wire_frame(&mut copying).await;
        assert_eq!(ready.0, b'G', "the server asks for the data");
        let data = wire::copy_data_frame(b"1\n");
        copying.write_all(&data).await.expect("send a row");

        // Act
        let (received, cassie) = server.stop(vec![copying]).await;
        let session = cassie.create_session("root", None);
        let rows = cassie.execute_sql(&session, "SELECT id FROM copied", vec![]);
        (received, rows.expect("read after shutdown").rows().len())
    });

    // Assert
    assert_eq!(only_error(&received[0]), Some(shutdown_error()));
    assert_eq!(rows, 0);
}

#[test]
fn should_tell_a_client_that_restores_a_database_that_the_server_shuts_down() {
    // Arrange
    let received = run(async {
        let server = Server::start().await;
        let mut restoring = server.session(&[]).await;
        let restore = wire::simple_query_frame("RESTORE DATABASE restored FROM STDIN");
        restoring.write_all(&restore).await.expect("start");
        let ready = wire::read_wire_frame(&mut restoring).await;
        assert_eq!(ready.0, b'G', "the server asks for the data");

        // Act
        server.stop(vec![restoring]).await.0
    });

    // Assert
    assert_eq!(only_error(&received[0]), Some(shutdown_error()));
}

#[test]
fn should_release_the_rows_of_an_open_transaction_before_the_connection_closes() {
    // Arrange
    let updated = run(async {
        let server = Server::start().await;
        let owner = server
            .session(&[
                "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
                "INSERT INTO held VALUES (1, 0)",
                "BEGIN",
                "UPDATE held SET v = 1 WHERE id = 1",
            ])
            .await;
        let (mut reader, mut writer) = owner.into_split();

        // Act
        server.shutdown.request();
        let (tag, _) = wire::read_wire_frame(&mut reader).await;
        assert_eq!(tag, b'E', "the owner is told");
        // The connection stays open for as long as its client keeps sending.
        let sending = tokio::spawn(async move {
            while writer.write_all(b"S\0\0\0\x04").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let cassie = Arc::clone(&server.cassie);
        let updated = tokio::task::spawn_blocking(move || {
            let session = cassie.create_session("root", None);
            for sql in [
                "SET statement_timeout = '900ms'",
                "UPDATE held SET v = v + 10 WHERE id = 1",
            ] {
                cassie
                    .execute_sql(&session, sql, vec![])
                    .map_err(|error| format!("{sql}: {error}"))?;
            }
            let rows = cassie.execute_sql(&session, "SELECT v FROM held", vec![]);
            Ok::<_, String>(rows.expect("read").rows().to_vec())
        })
        .await
        .expect("writer");
        sending.await.expect("sender");
        server.stop(Vec::new()).await;
        updated
    });

    // Assert
    assert_eq!(updated, Ok(vec![vec![cassie::types::Value::Int64(10)]]));
}
