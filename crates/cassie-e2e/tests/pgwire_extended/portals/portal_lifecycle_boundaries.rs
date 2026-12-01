use std::time::Duration;

use super::support_pgwire as support;
use super::support_portal_memory_calibration::{runtime as calibration_runtime, Fixture};

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

type Frames = Vec<(u8, Vec<u8>)>;

const SETUP: [&str; 2] = [
    "CREATE TABLE probe_t (id INT PRIMARY KEY, v TEXT)",
    "INSERT INTO probe_t (id, v) VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

/// Sends each batch in turn on one connection and returns the frames that
/// answer each batch through its `ReadyForQuery`.
fn run_batches(label: &str, batches: Vec<Vec<Vec<u8>>>) -> Vec<Frames> {
    let path = support::data_dir(label);
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in SETUP {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("setup sql");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let answers = runtime.block_on(async {
        let server = support::spawn_server(cassie).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect");
        let (read_half, mut writer) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        support::complete_startup(&mut reader, &mut writer).await;
        let mut answers = Vec::new();
        for batch in batches {
            support::write_frames(&mut writer, batch).await;
            answers.push(support::read_frames_until_ready_within(&mut reader, ANSWER_LIMIT).await);
        }
        server.stop().await;
        answers
    });
    let _ = std::fs::remove_dir_all(path);
    answers
}

fn kinds(frames: &Frames) -> String {
    frames
        .iter()
        .map(|(tag, _)| char::from(*tag).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn command_tags(frames: &Frames) -> Vec<String> {
    frames
        .iter()
        .filter(|(tag, _)| *tag == b'C')
        .map(|(_, payload)| String::from_utf8_lossy(&payload[..payload.len() - 1]).into_owned())
        .collect()
}

fn simple(sql: &str) -> Vec<Vec<u8>> {
    vec![support::simple_query_frame(sql)]
}

fn bind_portal(statement: &str, portal: &str) -> Vec<Vec<u8>> {
    vec![
        support::parse_frame(statement, "SELECT 3"),
        support::bind_frame(portal, statement, &[]),
        support::sync_frame(),
    ]
}

fn execute_portal(portal: &str) -> Vec<Vec<u8>> {
    vec![support::execute_frame(portal), support::sync_frame()]
}

#[test]
fn should_reject_rerun_given_completed_dml_portal_without_returning() {
    // Arrange
    let insert = vec![
        support::parse_frame("si", "INSERT INTO probe_t (id, v) VALUES (10, 'x')"),
        support::bind_frame("pi", "si", &[]),
        support::execute_frame("pi"),
        support::execute_frame("pi"),
        support::sync_frame(),
    ];

    // Act
    let answers = run_batches(
        "portal-life-dml-rerun",
        vec![simple("BEGIN"), insert, simple("ROLLBACK")],
    );

    // Assert
    assert_eq!(kinds(&answers[1]), "1 2 C E Z");
    assert_eq!(command_tags(&answers[1]), vec!["INSERT 0 1"]);
    assert_eq!(support::error_code(&answers[1]).as_deref(), Some("55000"));
}

#[test]
fn should_report_zero_row_tag_given_returning_portal_rerun_after_short_page() {
    // Arrange
    let returning = "INSERT INTO probe_t (id, v) VALUES (20, 'x'), (21, 'y') RETURNING id";
    let batch = vec![
        support::parse_frame("sr", returning),
        support::bind_frame("pr", "sr", &[]),
        support::execute_limited_frame("pr", 3),
        support::execute_limited_frame("pr", 3),
        support::execute_limited_frame("pr", 3),
        support::sync_frame(),
    ];

    // Act
    let answers = run_batches(
        "portal-life-returning-short",
        vec![simple("BEGIN"), batch, simple("ROLLBACK")],
    );

    // Assert
    assert_eq!(kinds(&answers[1]), "1 2 D D C C C Z");
    assert_eq!(
        command_tags(&answers[1]),
        vec!["INSERT 0 2", "INSERT 0 0", "INSERT 0 0"]
    );
}

#[test]
fn should_report_zero_row_tag_given_returning_portal_rerun_after_exact_boundary() {
    // Arrange
    let returning = "INSERT INTO probe_t (id, v) VALUES (30, 'x'), (31, 'y') RETURNING id";
    let batch = vec![
        support::parse_frame("sr", returning),
        support::bind_frame("pr", "sr", &[]),
        support::execute_limited_frame("pr", 2),
        support::execute_limited_frame("pr", 2),
        support::execute_limited_frame("pr", 2),
        support::sync_frame(),
    ];

    // Act
    let answers = run_batches(
        "portal-life-returning-exact",
        vec![simple("BEGIN"), batch, simple("ROLLBACK")],
    );

    // Assert
    assert_eq!(kinds(&answers[1]), "1 2 D D s C C Z");
    assert_eq!(command_tags(&answers[1]), vec!["INSERT 0 0", "INSERT 0 0"]);
}

#[test]
fn should_drop_portal_given_rollback_to_savepoint_older_than_bind() {
    // Arrange
    let batches = vec![
        simple("BEGIN"),
        simple("SAVEPOINT sp"),
        bind_portal("sg", "pg"),
        simple("ROLLBACK TO SAVEPOINT sp"),
        execute_portal("pg"),
        simple("ROLLBACK"),
    ];

    // Act
    let answers = run_batches("portal-life-rollback-drops", batches);

    // Assert
    assert_eq!(support::error_code(&answers[4]).as_deref(), Some("34000"));
    assert_eq!(support::data_rows(&answers[4]).len(), 0);
}

#[test]
fn should_keep_portal_given_rollback_to_savepoint_created_after_bind() {
    // Arrange
    let batches = vec![
        simple("BEGIN"),
        bind_portal("sg", "pg"),
        simple("SAVEPOINT sp"),
        simple("ROLLBACK TO SAVEPOINT sp"),
        execute_portal("pg"),
        simple("ROLLBACK"),
    ];

    // Act
    let answers = run_batches("portal-life-rollback-keeps", batches);

    // Assert
    assert_eq!(support::error_code(&answers[4]), None);
    assert_eq!(kinds(&answers[4]), "D C Z");
}

#[test]
fn should_keep_portal_given_release_savepoint_after_bind() {
    // Arrange
    let batches = vec![
        simple("BEGIN"),
        simple("SAVEPOINT sp"),
        bind_portal("sg", "pg"),
        simple("RELEASE SAVEPOINT sp"),
        execute_portal("pg"),
        simple("ROLLBACK"),
    ];

    // Act
    let answers = run_batches("portal-life-release-keeps", batches);

    // Assert
    assert_eq!(support::error_code(&answers[4]), None);
    assert_eq!(kinds(&answers[4]), "D C Z");
}

#[test]
fn should_drop_only_inner_portals_given_nested_savepoint_rollback() {
    // Arrange
    let inner = vec![
        support::bind_frame("pinner", "sg", &[]),
        support::sync_frame(),
    ];
    let batches = vec![
        simple("BEGIN"),
        simple("SAVEPOINT a"),
        bind_portal("sg", "pouter"),
        simple("SAVEPOINT b"),
        inner,
        simple("ROLLBACK TO SAVEPOINT b"),
        execute_portal("pouter"),
        execute_portal("pinner"),
        simple("ROLLBACK"),
    ];

    // Act
    let answers = run_batches("portal-life-nested", batches);

    // Assert
    assert_eq!(support::error_code(&answers[6]), None);
    assert_eq!(kinds(&answers[6]), "D C Z");
    assert_eq!(support::error_code(&answers[7]).as_deref(), Some("34000"));
}

#[test]
fn should_fold_portal_scope_into_enclosing_savepoint_given_release_then_new_savepoint() {
    // Arrange
    let batches = vec![
        simple("BEGIN"),
        simple("SAVEPOINT a"),
        simple("SAVEPOINT b"),
        bind_portal("sg", "pg"),
        simple("RELEASE SAVEPOINT b"),
        simple("SAVEPOINT c"),
        simple("ROLLBACK TO SAVEPOINT c"),
        execute_portal("pg"),
        simple("ROLLBACK TO SAVEPOINT a"),
        execute_portal("pg"),
        simple("ROLLBACK"),
    ];

    // Act
    let answers = run_batches("portal-life-release-fold", batches);

    // Assert
    assert_eq!(support::error_code(&answers[7]), None);
    assert_eq!(kinds(&answers[7]), "D C Z");
    assert_eq!(support::error_code(&answers[9]).as_deref(), Some("34000"));
}

#[test]
fn should_keep_portal_given_exact_boundary_page_when_retention_budget_is_exhausted() {
    // Arrange
    let source_peak = {
        let fixture = Fixture::new("portal-exact-boundary-calibration", None);
        let runtime = calibration_runtime();
        runtime.block_on(async {
            let mut client = fixture.connect().await;
            let first = client.page("exact_portal_one").await;
            assert_eq!(support::error_code(&first), None);
            let peak = usize::try_from(fixture.query().peak_accounted_memory_bytes)
                .expect("source peak fits usize");
            client.stop().await;
            peak
        })
    };
    let fixture = Fixture::new("portal-exact-boundary", Some(source_peak));
    let runtime = calibration_runtime();

    runtime.block_on(async {
        let mut client = fixture.connect().await;
        for portal in ["exact_one", "exact_two", "exact_three"] {
            assert_eq!(support::error_code(&client.page(portal).await), None);
        }

        // Act: the fourth portal's single page returns every row.
        let frames = client
            .cycle(vec![
                support::bind_frame("exact_four", "memory_stmt", &[]),
                support::execute_limited_frame("exact_four", 64),
                support::sync_frame(),
            ])
            .await;

        // Assert
        assert_eq!(support::error_code(&frames), None);
        assert_eq!(support::data_rows(&frames).len(), 64);
        assert_eq!(frames.iter().filter(|frame| frame.0 == b's').count(), 1);
        client.stop().await;
    });
}
