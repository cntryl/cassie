//! Row-limited portals over relations whose rows are stored elsewhere.
use std::time::Duration;

use cassie::app::Cassie;
use tokio::io::BufReader;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

const SETUP: [&str; 4] = [
    "CREATE TABLE paged_orders (id INT, total INT)",
    "INSERT INTO paged_orders (id, total) VALUES (1, 10), (2, 20), (3, 30)",
    "CREATE MATERIALIZED VIEW paged_totals AS SELECT id, total FROM paged_orders",
    "CREATE MATERIALIZED PROJECTION paged_projection AS SELECT id, total FROM paged_orders",
];

type Frames = Vec<(u8, Vec<u8>)>;
type Rows = Vec<Vec<Option<String>>>;

struct Connection {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Connection {
    async fn open(server: &support::PgwireServer) -> Self {
        let socket = TcpStream::connect(server.addr).await.expect("connect");
        let (read_half, mut writer) = socket.into_split();
        let mut reader = BufReader::new(read_half);
        support::complete_startup(&mut reader, &mut writer).await;
        Self { reader, writer }
    }

    async fn statement(&mut self, sql: &str) -> Frames {
        support::write_frames(&mut self.writer, vec![support::simple_query_frame(sql)]).await;
        let frames = support::read_frames_until_ready_within(&mut self.reader, ANSWER_LIMIT).await;
        assert_eq!(support::error_code(&frames), None, "{sql}: {frames:?}");
        frames
    }

    /// Sends `frames` and reads until the portal says how the page ended.
    async fn page(&mut self, frames: Vec<Vec<u8>>) -> Frames {
        support::write_frames(&mut self.writer, frames).await;
        let mut answered = Vec::new();
        loop {
            let read = support::read_wire_frame(&mut self.reader);
            let frame = tokio::time::timeout(ANSWER_LIMIT, read)
                .await
                .expect("page answer");
            let tag = frame.0;
            answered.push(frame);
            if matches!(tag, b's' | b'C' | b'E') {
                return answered;
            }
        }
    }

    async fn first_page(&mut self, sql: &str) -> Frames {
        self.page(vec![
            support::parse_frame("", sql),
            support::bind_frame("p", "", &[]),
            support::execute_limited_frame("p", 1),
            support::flush_frame(),
        ])
        .await
    }

    /// Takes one row at a time until the portal ends, then synchronizes.
    async fn remaining_pages(&mut self, first: Frames) -> Paged {
        let mut frames = first;
        while frames.last().is_some_and(|frame| frame.0 == b's') {
            let next = self
                .page(vec![
                    support::execute_limited_frame("p", 1),
                    support::flush_frame(),
                ])
                .await;
            frames.extend(next);
        }
        support::write_frames(&mut self.writer, vec![support::sync_frame()]).await;
        frames
            .extend(support::read_frames_until_ready_within(&mut self.reader, ANSWER_LIMIT).await);
        let mut rows = support::data_rows(&frames);
        rows.sort();
        Paged {
            rows,
            code: support::error_code(&frames),
        }
    }

    async fn paged(&mut self, sql: &str) -> Paged {
        let first = self.first_page(sql).await;
        self.remaining_pages(first).await
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Paged {
    rows: Rows,
    code: Option<String>,
}

fn block_on<T>(scenario: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario)
}

async fn start() -> (Cassie, support::PgwireServer, Connection) {
    let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let server = support::spawn_server(cassie.clone()).await;
    let mut connection = Connection::open(&server).await;
    for sql in SETUP {
        connection.statement(sql).await;
    }
    (cassie, server, connection)
}

fn expected(rows: &[&[&str]]) -> Paged {
    Paged {
        rows: rows
            .iter()
            .map(|row| row.iter().map(|value| Some((*value).to_string())).collect())
            .collect(),
        code: None,
    }
}

const TOTALS: [&[&str]; 3] = [&["1", "10"], &["2", "20"], &["3", "30"]];

fn page_in_fresh_server(sql: &str) -> Paged {
    block_on(async {
        let (_cassie, server, mut connection) = start().await;
        let paged = connection.paged(sql).await;
        server.stop().await;
        paged
    })
}

#[test]
fn should_page_a_materialized_view_given_named_columns() {
    // Arrange
    let sql = "SELECT id, total FROM paged_totals";

    // Act
    let paged = page_in_fresh_server(sql);

    // Assert
    assert_eq!(paged, expected(&TOTALS));
}

#[test]
fn should_page_a_materialized_view_given_a_wildcard() {
    // Arrange
    let sql = "SELECT * FROM paged_totals";

    // Act
    let paged = page_in_fresh_server(sql);

    // Assert
    assert_eq!(paged, expected(&TOTALS));
}

#[test]
fn should_page_a_materialized_projection_given_named_columns() {
    // Arrange
    let sql = "SELECT id, total FROM paged_projection";

    // Act
    let paged = page_in_fresh_server(sql);

    // Assert
    assert_eq!(paged, expected(&TOTALS));
}

#[test]
fn should_page_a_materialized_projection_given_a_wildcard() {
    // Arrange
    let sql = "SELECT * FROM paged_projection";

    // Act
    let paged = page_in_fresh_server(sql);

    // Assert
    assert_eq!(paged, expected(&TOTALS));
}

#[test]
fn should_keep_the_first_rows_given_a_refresh_between_two_pages() {
    for (relation, refresh) in [
        ("paged_totals", "REFRESH MATERIALIZED VIEW paged_totals"),
        (
            "paged_projection",
            "REFRESH MATERIALIZED PROJECTION paged_projection",
        ),
    ] {
        // Arrange
        let sql = format!("SELECT id, total FROM {relation}");

        // Act
        let (paged, fresh) = block_on(async {
            let (_cassie, server, mut reader) = start().await;
            let mut writer = Connection::open(&server).await;
            let first = reader.first_page(&sql).await;
            writer
                .statement("INSERT INTO paged_orders (id, total) VALUES (4, 40)")
                .await;
            writer.statement(refresh).await;
            let paged = reader.remaining_pages(first).await;
            let fresh = writer.statement(&sql).await;
            server.stop().await;
            (paged, support::data_rows(&fresh).len())
        });

        // Assert
        assert_eq!(paged, expected(&TOTALS), "{relation}");
        assert_eq!(fresh, 4, "{relation}");
    }
}

#[test]
fn should_keep_the_cursor_path_given_a_row_limited_table_portal() {
    // Arrange
    let sql = "SELECT id, total FROM paged_orders";

    // Act
    let (paged, cursor_pages) = block_on(async {
        let (cassie, server, mut connection) = start().await;
        let paged = connection.paged(sql).await;
        let cursor_pages = cassie.metrics()["pgwire"]["blocking_started_total"]
            ["pgwire_portal_page"]
            .as_u64()
            .unwrap_or_default();
        server.stop().await;
        (paged, cursor_pages)
    });

    // Assert
    assert_eq!(paged, expected(&TOTALS));
    assert!(cursor_pages > 0, "table pages should come from a cursor");
}
