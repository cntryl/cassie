//! Reads beside a statement that runs for long and a session that waits for it.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{limited_cassie, reaches, Frames, WaitingSession};
use cassie::app::Cassie;
use cassie::types::Value;
use cassie_storage::adapter::Midge;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

const READS: usize = 100;

/// Runs `opening` in one session while another one sleeps, and then reads a row
/// by its key in a third one. Returns the first answer that is not the row.
async fn first_wrong_read(opening: [&str; 2]) -> Option<String> {
    let cassie = limited_cassie(4);
    let addr = wire::spawn_server(cassie.clone()).await.addr;
    let mut reader = session(
        addr,
        &[
            "CREATE TABLE keyed (id INT PRIMARY KEY, v TEXT)",
            "CREATE TABLE unrelated (id INT PRIMARY KEY)",
            "INSERT INTO keyed VALUES (1, 'a'), (2, 'b')",
            // A read that waits for the sleeping session ends with 57014.
            "SET statement_timeout = '2s'",
        ],
    )
    .await;
    let [before, statement] = opening;
    let mut opener = session(addr, &[before]).await;
    let mut sleeper = session(addr, &[]).await;
    start(&cassie, &mut sleeper, "SELECT pg_sleep(60)").await;
    start(&cassie, &mut opener, statement).await;

    let mut wrong = None;
    for _ in 0..READS {
        let frames = reader.run("SELECT v FROM keyed WHERE id = 2").await;
        if wire::data_rows(&frames) != [[Some("b".to_owned())]] {
            wrong = Some(wire::error_code(&frames).unwrap_or_else(|| "no row".to_owned()));
            break;
        }
    }
    sleeper.cancel().await;
    opener.answer().await;
    wrong
}

async fn session(addr: SocketAddr, statements: &[&str]) -> WaitingSession {
    let mut session = WaitingSession::connect(addr).await;
    for sql in statements {
        let frames = session.run(sql).await;
        assert_eq!(wire::error_code(&frames), None, "{sql}");
    }
    session
}

/// Sends `sql` and returns once it got a query worker.
async fn start(cassie: &Cassie, session: &mut WaitingSession, sql: &str) {
    let admitted = || {
        cassie.metrics()["runtime"]["query_admission_permits"]
            .as_u64()
            .expect("admission counter")
    };
    let before = admitted();
    session.send(vec![wire::simple_query_frame(sql)]).await;
    assert!(reaches(|| admitted() > before).await, "must start: {sql}");
}

/// Refs #2001.
#[test]
fn should_answer_a_keyed_read_while_another_session_waits_for_a_long_statement() {
    // Arrange
    let openings = [
        [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "SELECT v FROM keyed WHERE id = 1",
        ],
        ["SELECT 1", "CREATE TABLE added (id INT PRIMARY KEY)"],
        ["SELECT 1", "DROP TABLE unrelated"],
        ["SELECT 1", "ALTER TABLE unrelated ADD COLUMN v INT"],
    ];

    // Act
    let servers = openings.map(|opening| {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("wire runtime")
                .block_on(first_wrong_read(opening))
        })
    });
    let outcomes = servers.map(|server| server.join().expect("the scenario ends"));

    // Assert
    assert_eq!(
        outcomes,
        openings.map(|_| None),
        "reads beside {openings:?}"
    );
}

/// Runs `scenario` on a runtime that does not wait for blocked statements when it ends.
fn run<Output>(scenario: impl std::future::Future<Output = Output>) -> Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let output = runtime.block_on(scenario);
    runtime.shutdown_background();
    output
}

/// Refs #2001.
#[test]
fn should_answer_a_keyed_read_of_another_database_while_a_snapshot_waits() {
    // Arrange
    let scenario = async {
        let cassie = limited_cassie(4);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        session(
            addr,
            &[
                "CREATE DATABASE reports",
                "CREATE TABLE opened (id INT PRIMARY KEY)",
            ],
        )
        .await;
        let socket = TcpStream::connect(addr).await.expect("connect pgwire");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup_as(
            &mut reader,
            &mut writer,
            "root",
            "reports",
            crate::support_sql::test_root_password(),
        )
        .await;
        for sql in [
            "CREATE TABLE keyed (id INT PRIMARY KEY, v TEXT)",
            "INSERT INTO keyed VALUES (2, 'b')",
            "SET statement_timeout = '2s'",
        ] {
            wire::write_frames(&mut writer, vec![wire::simple_query_frame(sql)]).await;
            let frames =
                wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await;
            assert_eq!(wire::error_code(&frames), None, "{sql}");
        }
        let mut opener = session(addr, &["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"]).await;
        let mut sleeper = session(addr, &[]).await;
        start(&cassie, &mut sleeper, "SELECT pg_sleep(60)").await;
        start(&cassie, &mut opener, "SELECT id FROM opened").await;

        let mut wrong = None;
        for _ in 0..READS {
            let query = wire::simple_query_frame("SELECT v FROM keyed WHERE id = 2");
            wire::write_frames(&mut writer, vec![query]).await;
            let frames =
                wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(10)).await;
            if wire::data_rows(&frames) != [[Some("b".to_owned())]] {
                wrong = Some(wire::error_code(&frames).unwrap_or_else(|| "no row".to_owned()));
                break;
            }
        }
        sleeper.cancel().await;
        opener.answer().await;
        wrong
    };

    // Act
    let wrong = run(scenario);

    // Assert
    assert_eq!(wrong, None);
}

/// The backup image of the default database.
fn database_image(cassie: &Cassie) -> Vec<u8> {
    let mut backup = cassie
        .begin_database_backup("postgres")
        .expect("begin the backup");
    let mut image = Vec::new();
    while let Some(chunk) = backup.next_chunk().expect("read the backup") {
        image.extend_from_slice(&chunk);
    }
    image
}

/// A restore into a new database publishes its catalog while another session runs a long
/// statement. Refs #2001.
#[test]
fn should_answer_a_keyed_read_while_a_restore_waits_for_a_long_statement() {
    // Arrange
    let scenario = async {
        let cassie = limited_cassie(4);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut reader = session(
            addr,
            &[
                "CREATE TABLE keyed (id INT PRIMARY KEY, v TEXT)",
                "INSERT INTO keyed VALUES (2, 'b')",
                "SET statement_timeout = '2s'",
            ],
        )
        .await;
        let image = database_image(&cassie);
        let mut restore = cassie
            .begin_database_restore("copy")
            .expect("begin the restore");
        let mut sleeper = session(addr, &[]).await;
        start(&cassie, &mut sleeper, "SELECT pg_sleep(60)").await;
        let restoring = std::thread::spawn(move || {
            restore
                .push_chunk(&image)
                .and_then(|()| restore.finish())
                .map_err(|error| error.to_string())
        });

        // Act: read for long enough that the restore reaches its publication.
        let started = Instant::now();
        let mut wrong = None;
        while started.elapsed() < Duration::from_secs(1) {
            let frames = reader.run("SELECT v FROM keyed WHERE id = 2").await;
            if wire::data_rows(&frames) != [[Some("b".to_owned())]] {
                wrong = Some(wire::error_code(&frames).unwrap_or_else(|| "no row".to_owned()));
                break;
            }
        }
        sleeper.cancel().await;
        (wrong, restoring.join().expect("the restore ends"))
    };

    // Act
    let (wrong, restored) = run(scenario);

    // Assert
    assert_eq!(wrong, None);
    assert_eq!(restored, Ok(()));
}

/// Starts `CREATE INDEX` on another thread and returns once it has built its data and
/// holds the catalog lock. It stays there until the returned sender releases it.
fn hold_an_index_build(
    cassie: &Cassie,
    build_ended: &Arc<AtomicBool>,
) -> (mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
    let (entered, has_entered) = mpsc::channel();
    let (release, resumed) = mpsc::channel();
    let cassie = cassie.clone();
    let build_ended = Arc::clone(build_ended);
    let build = std::thread::spawn(move || {
        Midge::observe_next_index_build_for_test(move || {
            let _ = entered.send(());
            let _ = resumed.recv_timeout(Duration::from_secs(20));
            build_ended.store(true, Ordering::Release);
            Ok(())
        });
        let owner = cassie.create_session("root", None);
        cassie
            .execute_sql(&owner, "CREATE INDEX unrelated_v ON unrelated (v)", vec![])
            .is_ok()
    });
    has_entered
        .recv_timeout(Duration::from_secs(10))
        .expect("the index build reaches its publication");
    (release, build)
}

/// What `frames` answered: a SQLSTATE, or the rows.
fn outcome(frames: &Frames) -> String {
    wire::error_code(frames).unwrap_or_else(|| format!("{:?}", wire::data_rows(frames)))
}

/// `Bind`, `Describe` and `Execute` either run beside the index build or end on a cancel
/// request. They must not wait for the build without looking at it. Refs #2001.
#[test]
fn should_end_a_canceled_bind_that_meets_an_index_build() {
    // Arrange
    let scenario = async {
        let cassie = limited_cassie(4);
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut reader = session(
            addr,
            &[
                "CREATE TABLE keyed (id INT PRIMARY KEY, v TEXT)",
                "CREATE TABLE unrelated (id INT PRIMARY KEY, v INT)",
                "INSERT INTO keyed VALUES (2, 'b')",
                "INSERT INTO unrelated VALUES (1, 1)",
            ],
        )
        .await;
        reader
            .send(vec![
                wire::parse_frame("keyed", "SELECT v FROM keyed WHERE id = 2"),
                wire::sync_frame(),
            ])
            .await;
        assert_eq!(wire::error_code(&reader.answer().await), None, "prepare");
        let build_ended = Arc::new(AtomicBool::new(false));
        let (release, build) = hold_an_index_build(&cassie, &build_ended);

        reader
            .send(vec![
                wire::bind_frame("", "keyed", &[]),
                wire::describe_portal_frame(""),
                wire::execute_frame(""),
                wire::sync_frame(),
            ])
            .await;
        let answer = outcome(&reader.cancel().await);
        let answered_after_the_build = build_ended.load(Ordering::Acquire);
        let _ = release.send(());
        (answer, answered_after_the_build, build.join())
    };

    // Act
    let (answer, answered_after_the_build, build) = run(scenario);

    // Assert
    assert!(build.expect("index build thread"), "the index is created");
    assert!(
        !answered_after_the_build,
        "the canceled statement waited for the index build: {answer}"
    );
    let expected = [
        "57014".to_owned(),
        format!("{:?}", [[Some("b".to_owned())]]),
    ];
    assert!(expected.contains(&answer), "{answer}");
}

/// Refs #2001. A table and the log row that names it are published in turn, so
/// a snapshot may see the newest table without its row but never the reverse.
#[test]
fn should_capture_data_and_catalog_at_one_boundary_beside_overlapping_readers() {
    // Arrange
    const TABLES: i64 = 20;
    let cassie = limited_cassie(8);
    let execute = |session: &cassie::app::CassieSession, sql: &str| {
        cassie
            .execute_sql(session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    };
    let session = cassie.create_session("root", None);
    execute(&session, "CREATE TABLE made (n INT PRIMARY KEY)");
    let done = AtomicBool::new(false);

    // Act
    let snapshots = std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                let session = cassie.create_session("root", None);
                while !done.load(Ordering::Relaxed) {
                    execute(&session, "SELECT pg_sleep(0.02)");
                }
            });
        }
        let snapshots = scope.spawn(|| {
            let session = cassie.create_session("root", None);
            let mut seen = Vec::new();
            while !done.load(Ordering::Relaxed) {
                execute(&session, "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
                let rows = execute(&session, "SELECT count(*) FROM made");
                let tables = execute(
                    &session,
                    "SELECT count(*) FROM pg_class WHERE relkind = 'r' AND relname LIKE 'made\\_%'",
                );
                execute(&session, "COMMIT");
                seen.push((rows[0][0].clone(), tables[0][0].clone()));
            }
            seen
        });
        for n in 0..TABLES {
            execute(&session, &format!("CREATE TABLE made_{n} (id INT)"));
            execute(&session, &format!("INSERT INTO made VALUES ({n})"));
        }
        done.store(true, Ordering::Relaxed);
        snapshots.join().expect("captures finish")
    });

    // Assert
    assert!(!snapshots.is_empty(), "a capture finished");
    let torn = snapshots
        .iter()
        .filter(|(rows, tables)| match (rows, tables) {
            (Value::Int64(rows), Value::Int64(tables)) => tables - rows != 0 && tables - rows != 1,
            _ => true,
        })
        .collect::<Vec<_>>();
    assert!(torn.is_empty(), "{torn:?}");
}
