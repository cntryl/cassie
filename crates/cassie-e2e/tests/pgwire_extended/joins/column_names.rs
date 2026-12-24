//! Prepared statements over column lists (#2107, #2113) and schema-qualified
//! quoted table names (#2111) over the wire.

use std::time::Duration;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);
const SETUP: &[&str] = &[
    "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
    "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
    r#"CREATE TABLE "Mix" (k INT PRIMARY KEY, u BIGINT)"#,
    "INSERT INTO n1 VALUES (1, 7)",
    "INSERT INTO i1 VALUES (7, 'ann')",
    r#"INSERT INTO "Mix" VALUES (1, 7)"#,
];

type Rows = Vec<Vec<Option<String>>>;

/// Parses, binds and executes `sql` with the text parameters `params`.
async fn answer(
    address: std::net::SocketAddr,
    sql: &str,
    params: &[&str],
) -> (Option<String>, Rows) {
    let mut socket = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    let (read_half, mut writer) = socket.split();
    let mut reader = tokio::io::BufReader::new(read_half);
    support::complete_startup(&mut reader, &mut writer).await;
    support::write_frames(
        &mut writer,
        vec![
            support::parse_frame("names", sql),
            support::bind_frame("", "names", params),
            support::describe_portal_frame(""),
            support::execute_frame(""),
            support::sync_frame(),
        ],
    )
    .await;
    let frames = support::read_frames_until_ready_within(&mut reader, ANSWER_LIMIT).await;
    (support::error_code(&frames), support::data_rows(&frames))
}

#[test]
fn should_read_listed_columns_by_position_over_the_wire() {
    // Arrange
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

    // Act
    let (listed, repeated, qualified) = runtime.block_on(async {
        let server = support::spawn_server(cassie).await;
        let listed = answer(
            server.addr,
            "SELECT a, b FROM n1 x(a, b) WHERE a = $1",
            &["1"],
        )
        .await;
        let repeated = answer(
            server.addr,
            "SELECT a, b FROM (SELECT n1.k, i1.id AS k FROM n1 JOIN i1 ON i1.id = n1.u) q(a, b) \
             WHERE b = $1",
            &["7"],
        )
        .await;
        let qualified = answer(
            server.addr,
            r#"SELECT public."Mix".u, i1.email FROM i1 JOIN public."Mix" ON i1.id = public."Mix".u WHERE public."Mix".k = $1"#,
            &["1"],
        )
        .await;
        server.stop().await;
        (listed, repeated, qualified)
    });

    // Assert
    let text = |values: [&str; 2]| (None, vec![values.map(|v| Some(v.to_owned())).to_vec()]);
    assert_eq!(listed, text(["1", "7"]));
    assert_eq!(repeated, text(["1", "7"]));
    assert_eq!(qualified, text(["7", "ann"]));
}

#[test]
fn should_type_parameters_by_the_listed_column() {
    // Arrange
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
    let queries: [(&str, &str); 9] = [
        ("SELECT a, b FROM n1 x(a, b) WHERE x.a = $1", "1"),
        ("SELECT a, u FROM n1 x(a) WHERE a = $1", "1"),
        (
            "SELECT a, b FROM (SELECT * FROM n1) x(a, b) WHERE a = $1",
            "1",
        ),
        (
            "WITH c(a, b) AS (SELECT * FROM n1) SELECT a, b FROM c WHERE a = $1",
            "1",
        ),
        (
            "WITH c AS (SELECT * FROM n1) SELECT a, b FROM c y(a, b) WHERE a = $1",
            "1",
        ),
        (
            "SELECT a, b FROM n1 x(a, b) JOIN i1 ON i1.id = x.b WHERE a = $1",
            "1",
        ),
        (
            "SELECT s.a, s.b FROM (SELECT a, b FROM n1 x(a, b)) s WHERE s.a = $1",
            "1",
        ),
        ("SELECT a, b FROM n1 x(a, b) WHERE a IN ($1, 5)", "1"),
        ("SELECT b, a FROM i1 x(a, b) WHERE b = $1", "ann"),
    ];

    // Act
    let answers = runtime.block_on(async {
        let server = support::spawn_server(cassie).await;
        let mut answers = Vec::new();
        for (sql, param) in queries {
            answers.push((sql, answer(server.addr, sql, &[param]).await));
        }
        server.stop().await;
        answers
    });

    // Assert
    for (index, (sql, found)) in answers.into_iter().enumerate() {
        let values = if index == 8 { ["ann", "7"] } else { ["1", "7"] };
        let row = values.map(|v| Some(v.to_owned())).to_vec();
        assert_eq!(found, (None, vec![row]), "{sql}");
    }
}
