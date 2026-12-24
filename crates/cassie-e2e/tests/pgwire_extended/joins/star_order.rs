//! A prepared `SELECT *` over reordered joins describes and returns its
//! columns in `FROM` order, also in binary.

use std::time::Duration;

use super::support_pgwire as support;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);
const SETUP: &[&str] = &[
    "CREATE TABLE orders (amount INT, region_key INT, product_key INT)",
    "CREATE TABLE regions (region_key INT, region TEXT)",
    "CREATE TABLE products (product_key INT, product TEXT)",
    "INSERT INTO orders VALUES (10, 1, 1), (20, 1, 1), (30, 1, 1), (40, 1, 1)",
    "INSERT INTO regions VALUES (1, 'north')",
    "INSERT INTO products VALUES (1, 'apple')",
];

type Description = Vec<(String, i32, i16)>;
type Rows = Vec<Vec<Option<String>>>;

/// Describes the statement and its binary portal, then executes it.
async fn answer(address: std::net::SocketAddr, sql: &str) -> (Vec<Description>, Rows) {
    let mut socket = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    let (read_half, mut writer) = socket.split();
    let mut reader = tokio::io::BufReader::new(read_half);
    support::complete_startup(&mut reader, &mut writer).await;
    support::write_frames(
        &mut writer,
        vec![
            support::parse_frame("star", sql),
            support::describe_statement_frame("star"),
            support::bind_frame_with_formats("", "star", &[], &[], &[1]),
            support::describe_portal_frame(""),
            support::execute_frame(""),
            support::sync_frame(),
        ],
    )
    .await;
    let frames = support::read_frames_until_ready_within(&mut reader, ANSWER_LIMIT).await;
    assert_eq!(support::error_code(&frames), None, "{sql}");
    let descriptions = frames
        .iter()
        .filter(|frame| frame.0 == b'T')
        .map(|frame| {
            support::parse_row_description(&frame.1)
                .into_iter()
                .map(|field| (field.name, field.type_oid, field.format_code))
                .collect()
        })
        .collect();
    let mut rows = support::data_rows(&frames);
    rows.sort();
    (descriptions, rows)
}

#[test]
fn should_answer_a_prepared_joined_wildcard_in_from_order() {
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
    let (plain, aliased) = runtime.block_on(async {
        let server = support::spawn_server(cassie).await;
        let plain = answer(
            server.addr,
            "SELECT * FROM orders \
             JOIN regions ON regions.region_key = orders.region_key \
             JOIN products ON products.product_key = orders.product_key",
        )
        .await;
        let aliased = answer(
            server.addr,
            "SELECT * FROM orders o \
             JOIN regions r ON r.region_key = o.region_key \
             JOIN products p ON p.product_key = o.product_key",
        )
        .await;
        server.stop().await;
        (plain, aliased)
    });

    // Assert
    assert_eq!(plain, aliased);
}
