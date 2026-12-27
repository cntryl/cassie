//! Shared team and invoice oracles for embedded and paged pgwire reads.

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled, OperatorSwitchingEnabled};
use cassie::types::Value;
use cassie_runtime::{CassieError, QueryResult};

use crate::single_worker::{block_on, Connection, Frames};
use crate::support_pgwire as wire;

#[path = "read_model_answers/budgets.rs"]
mod budgets;
#[path = "read_model_answers/retry.rs"]
mod retry;

const UNMATCHED: &str =
    "SELECT i.id FROM invoice i LEFT JOIN team t ON i.team_id = t.id AND i.tenant = t.tenant
     WHERE t.id IS NULL ORDER BY i.id";
const TENANT_JOIN: &str =
    "SELECT i.id, t.region FROM invoice i LEFT JOIN team t ON i.team_id = t.id AND i.tenant = t.tenant
     WHERE i.tenant = 7 ORDER BY i.id";
const TOTAL: &str = "SELECT SUM(cents), COUNT(*) FROM invoice
                     WHERE booked BETWEEN DATE '2025-04-01' AND DATE '2025-06-30'";
const PAGE: &str = "SELECT id, cents, booked FROM invoice
                    WHERE tenant = $1 AND (booked <= $2 OR booked IS NULL)
                    ORDER BY booked DESC NULLS LAST, id DESC";
const BOUNDED_JOIN: &str = "SELECT invoice.id, team.id FROM team JOIN invoice
                           ON team.id = invoice.team_id LIMIT 8";
const JOIN_ROWS: [(i64, i64); 8] = [
    (1, 1),
    (2, 1),
    (3, 2),
    (4, 3),
    (6, 3),
    (7, 4),
    (8, 2),
    (10, 3),
];
const INVOICE_TEAM_INDEX: &str = "CREATE INDEX invoice_team_idx ON invoice(team_id)";
const SHARED_BUDGET: usize = 4 * 1024 * 1024;
const STAGED: [&str; 3] = [
    "UPDATE invoice SET cents = 28, team_id = 2 WHERE id = 2",
    "DELETE FROM invoice WHERE id = 6",
    "INSERT INTO invoice VALUES (11,7,1,3,true,DATE '2025-04-02')",
];

fn fixture(storage: &str) -> Cassie {
    fixture_with_budget(storage, None)
}

fn fixture_with_budget(storage: &str, shared_budget: Option<NonZeroUsize>) -> Cassie {
    fixture_from_config(storage, fixture_config(shared_budget))
}

fn fixture_config(shared_budget: Option<NonZeroUsize>) -> CassieRuntimeConfig {
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("configuration"),
    );
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.vectorized_joins_enabled = true;
    config.limits.vectorized_join_batch_size = 8;
    config.limits.adaptive_execution_enabled = false;
    config.limits.operator_switching_enabled = OperatorSwitchingEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    if let Some(budget) = shared_budget {
        config.limits.query_memory_budget_bytes = budget.get();
        config.limits.shared_query_memory_budget_bytes = Some(budget);
    }
    config
}

fn fixture_from_config(storage: &str, config: CassieRuntimeConfig) -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE team (id INT PRIMARY KEY, tenant INT NOT NULL, region TEXT)",
        "INSERT INTO team VALUES (1,7,'east'),(2,7,'east'),(3,9,'west'),(4,7,NULL),(5,7,'north')",
        &format!(
            "CREATE TABLE invoice (id INT PRIMARY KEY, tenant INT NOT NULL, team_id INT,
                                         cents INT, paid BOOLEAN, booked DATE) {storage}"
        ),
        "INSERT INTO invoice VALUES
           (1,7,1,20,true,DATE '2025-04-01'),(2,7,1,20,false,DATE '2025-04-01'),
           (3,7,2,-5,NULL,DATE '2025-03-31'),(4,7,3,10,true,DATE '2025-06-30'),
           (5,7,NULL,10,false,NULL),(6,9,3,30,true,DATE '2025-05-01'),
           (7,7,4,NULL,true,DATE '2025-07-01'),(8,7,2,0,false,DATE '2025-06-30'),
           (9,7,7,-1,NULL,DATE '2025-06-30'),(10,9,3,30,true,DATE '2025-05-01')",
    ] {
        cassie
            .execute_sql(&session, statement, vec![])
            .unwrap_or_else(|error| panic!("{storage}: {statement}: {error}"));
    }
    cassie
}

fn text_rows<const WIDTH: usize>(rows: &[[Option<&str>; WIDTH]]) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| row.iter().map(|value| value.map(str::to_owned)).collect())
        .collect()
}

fn assert_complete(frames: &Frames, command: &[u8], status: &[u8]) {
    assert_eq!(wire::error_code(frames), None, "{frames:?}");
    let completions: Vec<_> = frames
        .iter()
        .filter(|(tag, _)| *tag == b'C')
        .map(|(_, body)| body.as_slice())
        .collect();
    assert_eq!(completions, [command]);
    assert_eq!(
        frames.last().map(|(tag, body)| (*tag, body.as_slice())),
        Some((b'Z', status))
    );
}

fn assert_page_descriptor(frames: &Frames, format: i16) {
    let (_, payload) = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("row description");
    let fields = wire::parse_row_description(payload);
    let actual: Vec<_> = fields
        .iter()
        .map(|field| {
            (
                field.name.as_str(),
                field.type_oid,
                field.type_size,
                field.type_mod,
                field.format_code,
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            ("id", 23, 4, -1, format),
            ("cents", 23, 4, -1, format),
            ("booked", 1082, 4, -1, format)
        ]
    );
}

async fn text_page(connection: &mut Connection) -> Frames {
    connection
        .send(vec![
            wire::parse_frame_with_types("invoice_text", PAGE, &[23, 1082]),
            wire::bind_frame("invoice_text_page", "invoice_text", &["7", "2025-07-01"]),
            wire::describe_portal_frame("invoice_text_page"),
            wire::execute_frame("invoice_text_page"),
            wire::sync_frame(),
        ])
        .await;
    connection.ready().await
}

async fn first_binary_page(connection: &mut Connection) -> Frames {
    prepare_binary_page(connection).await;
    bind_first_binary_page(connection).await
}

async fn prepare_binary_page(connection: &mut Connection) {
    connection
        .send(vec![
            wire::parse_frame_with_types("invoice_binary", PAGE, &[23, 1082]),
            wire::describe_statement_frame("invoice_binary"),
            wire::sync_frame(),
        ])
        .await;
    let described = connection.ready().await;
    let (_, types) = described
        .iter()
        .find(|(tag, _)| *tag == b't')
        .expect("parameter description");
    assert_eq!(wire::parse_parameter_description(types), [23, 1082]);
    assert_page_descriptor(&described, 0);
}

async fn bind_first_binary_page(connection: &mut Connection) -> Frames {
    let tenant = 7_i32.to_be_bytes();
    let cutoff = 9_313_i32.to_be_bytes(); // 2025-07-01, days from the wire epoch.
    connection
        .send(vec![
            wire::bind_frame_with_formats(
                "invoice_page",
                "invoice_binary",
                &[1],
                &[Some(&tenant), Some(&cutoff)],
                &[1],
            ),
            wire::describe_portal_frame("invoice_page"),
            wire::execute_limited_frame("invoice_page", 2),
            wire::sync_frame(),
        ])
        .await;
    connection.ready().await
}

fn assert_index_probe(cassie: &Cassie, select: impl Fn(&str) -> QueryResult, indexed: bool) {
    let before = cassie.metrics();
    let result = select("SELECT id, cents FROM invoice WHERE team_id = 1 ORDER BY id");
    let after = cassie.metrics();
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(1), Value::Int64(20)],
            vec![Value::Int64(2), Value::Int64(20)],
        ]
    );
    let scans = |metrics: &serde_json::Value| {
        metrics["read_paths"]["index_seek_scans"]
            .as_u64()
            .expect("seek counter")
    };
    if indexed {
        assert!(scans(&after) > scans(&before), "{after:?}");
        assert_eq!(
            after["read_paths"]["last_index_scan_index"].as_str(),
            Some("postgres.public.invoice_team_idx")
        );
    } else {
        assert_eq!(scans(&after), scans(&before));
    }
}

fn assert_bounded_inner_join(cassie: &Cassie, select: &impl Fn(&str) -> QueryResult) {
    let before = cassie.metrics();
    let rows = select(BOUNDED_JOIN);
    let after = cassie.metrics();
    let mut actual: Vec<_> = rows
        .rows()
        .iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(invoice), Value::Int64(team)] => (*invoice, *team),
            _ => panic!("integer join output: {row:?}"),
        })
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, JOIN_ROWS);
    let seeks = |metrics: &serde_json::Value| {
        metrics["read_paths"]["index_seek_scans"]
            .as_u64()
            .expect("seek counter")
    };
    assert!(seeks(&after) > seeks(&before), "{after:?}");
    assert_eq!(after["joins"]["last_strategy"].as_str(), Some("vectorized"));
}

async fn assert_staged_bounded_join_fallback(cassie: &Cassie, reader: &mut Connection) {
    let before = cassie.runtime().snapshot();
    let result = reader.statement(BOUNDED_JOIN).await;
    let after = cassie.runtime().snapshot();
    assert_complete(&result, b"SELECT 8\0", b"T");
    let mut rows = wire::data_rows(&result);
    rows.sort_unstable();
    assert_eq!(
        rows,
        text_rows(&[
            [Some("1"), Some("1")],
            [Some("10"), Some("3")],
            [Some("11"), Some("1")],
            [Some("2"), Some("2")],
            [Some("3"), Some("2")],
            [Some("4"), Some("3")],
            [Some("7"), Some("4")],
            [Some("8"), Some("2")],
        ])
    );
    assert_eq!(
        after.read_paths.index_seek_scans,
        before.read_paths.index_seek_scans
    );
    assert!(after.read_paths.collection_scans > before.read_paths.collection_scans);
    assert_eq!(after.joins.executions, before.joins.executions + 1);
}

/// Refs #1866
/// Refs #1867
#[test]
fn should_preserve_read_model_answers_across_staged_invoice_writes() {
    // Arrange
    block_on(async {
        for storage in ["", "USING columnar"] {
            let cassie = fixture(storage);
            let session = cassie.create_session("tester", None);
            let select = |sql: &str| cassie.execute_sql(&session, sql, vec![]).expect(sql);
            let server = wire::spawn_server(cassie.clone()).await;
            let mut reader = Connection::open(&server).await;

            // Act
            assert_index_probe(&cassie, select, false);
            reader.statement(INVOICE_TEAM_INDEX).await;
            reader
                .statement("CREATE INDEX invoice_tenant_booked_idx ON invoice(tenant, booked)")
                .await;
            assert_index_probe(&cassie, select, true);
            if storage.is_empty() {
                assert_bounded_inner_join(&cassie, &select);
            }
            let unmatched = reader.statement(UNMATCHED).await;

            // Assert
            assert_complete(&unmatched, b"SELECT 3\0", b"I");
            assert_eq!(
                wire::data_rows(&unmatched),
                text_rows(&[[Some("4")], [Some("5")], [Some("9")]])
            );
            let joined = reader.statement(TENANT_JOIN).await;
            assert_eq!(
                wire::data_rows(&joined),
                text_rows(&[
                    [Some("1"), Some("east")],
                    [Some("2"), Some("east")],
                    [Some("3"), Some("east")],
                    [Some("4"), None],
                    [Some("5"), None],
                    [Some("7"), None],
                    [Some("8"), Some("east")],
                    [Some("9"), None],
                ])
            );
            assert_eq!(
                select(TOTAL).rows(),
                &[vec![Value::Int64(109), Value::Int64(7)]]
            );
            let wrong_tenant = reader
                .statement("SELECT SUM(cents), COUNT(*) FROM invoice WHERE tenant = 9 AND id = 2")
                .await;
            assert_eq!(
                wire::data_rows(&wrong_tenant),
                text_rows(&[[None, Some("0")]])
            );
            for completion in ["ROLLBACK", "COMMIT"] {
                reader.statement("BEGIN").await;
                for statement in STAGED {
                    reader.statement(statement).await;
                }
                if storage.is_empty() {
                    assert_staged_bounded_join_fallback(&cassie, &mut reader).await;
                }
                let staged = reader.statement(TOTAL).await;
                assert_complete(&staged, b"SELECT 1\0", b"T");
                assert_eq!(
                    wire::data_rows(&staged),
                    text_rows(&[[Some("90"), Some("7")]])
                );
                assert_eq!(
                    select(TOTAL).rows(),
                    &[vec![Value::Int64(109), Value::Int64(7)]]
                );
                reader.statement(completion).await;
                let visible = if completion == "COMMIT" { 90 } else { 109 };
                assert_eq!(
                    select(TOTAL).rows(),
                    &[vec![Value::Int64(visible), Value::Int64(7)]]
                );
            }
            server.stop().await;
        }
    });
}

fn binary_row(values: [Option<i32>; 3]) -> Vec<u8> {
    let mut body = 3_i16.to_be_bytes().to_vec();
    for value in values {
        if let Some(value) = value {
            body.extend_from_slice(&4_i32.to_be_bytes());
            body.extend_from_slice(&value.to_be_bytes());
        } else {
            body.extend_from_slice(&(-1_i32).to_be_bytes());
        }
    }
    body
}

fn binary_rows(frames: &Frames) -> Vec<&[u8]> {
    frames
        .iter()
        .filter(|(tag, _)| *tag == b'D')
        .map(|(_, body)| body.as_slice())
        .collect()
}

fn assert_snapshot_pages(first: &Frames, second: &Frames) {
    assert_page_descriptor(first, 1);
    assert_eq!(
        first.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        b"2TDDsZ"
    );
    assert_eq!(
        first.last().map(|(_, body)| body.as_slice()),
        Some(&b"T"[..])
    );
    let expected = [
        [Some(7), None, Some(9_313)],
        [Some(9), Some(-1), Some(9_312)],
        [Some(8), Some(0), Some(9_312)],
        [Some(4), Some(10), Some(9_312)],
        [Some(2), Some(20), Some(9_222)],
        [Some(1), Some(20), Some(9_222)],
        [Some(3), Some(-5), Some(9_221)],
        [Some(5), Some(10), None],
    ]
    .map(binary_row);
    assert_eq!(
        binary_rows(first),
        expected[..2].iter().map(Vec::as_slice).collect::<Vec<_>>()
    );
    assert_eq!(
        binary_rows(second),
        expected[2..].iter().map(Vec::as_slice).collect::<Vec<_>>()
    );
    assert_complete(second, b"SELECT 6\0", b"T");
}

/// Refs #1866
/// Refs #1867
#[test]
fn should_resume_ordered_binary_invoice_pages_on_their_original_snapshot() {
    // Arrange
    block_on(async {
        for storage in ["", "USING columnar"] {
            let server = wire::spawn_server(fixture(storage)).await;
            let mut reader = Connection::open(&server).await;
            let mut writer = Connection::open(&server).await;
            writer
                .statement("CREATE INDEX invoice_tenant_booked_idx ON invoice(tenant, booked)")
                .await;
            reader
                .statement("BEGIN ISOLATION LEVEL REPEATABLE READ")
                .await;
            let first = first_binary_page(&mut reader).await;
            writer.statement("BEGIN").await;
            writer
                .statement("UPDATE invoice SET cents = 28 WHERE id = 2")
                .await;
            writer.statement("DELETE FROM invoice WHERE id = 8").await;
            writer.statement("COMMIT").await;

            // Act
            reader
                .send(vec![
                    wire::execute_limited_frame("invoice_page", 7),
                    wire::sync_frame(),
                ])
                .await;
            let second = reader.ready().await;
            let fresh = text_page(&mut writer).await;

            // Assert
            assert_snapshot_pages(&first, &second);
            assert_page_descriptor(&fresh, 0);
            assert_complete(&fresh, b"SELECT 7\0", b"I");
            assert_eq!(
                wire::data_rows(&fresh),
                text_rows(&[
                    [Some("7"), None, Some("2025-07-01")],
                    [Some("9"), Some("-1"), Some("2025-06-30")],
                    [Some("4"), Some("10"), Some("2025-06-30")],
                    [Some("2"), Some("28"), Some("2025-04-01")],
                    [Some("1"), Some("20"), Some("2025-04-01")],
                    [Some("3"), Some("-5"), Some("2025-03-31")],
                    [Some("5"), Some("10"), None],
                ])
            );
            reader.statement("COMMIT").await;
            server.stop().await;
        }
    });
}

fn assert_exact_shared_boundary(cassie: &Cassie, budget: usize) {
    let runtime = cassie.runtime();
    let before = runtime
        .snapshot()
        .query
        .shared_current_accounted_memory_bytes;
    assert!(before > 0);
    let remaining = budget - usize::try_from(before).expect("retained memory fits usize");
    let competing = runtime.query_controls(Instant::now());
    let probe = runtime.query_controls(Instant::now());
    let below = competing
        .reserve_query_memory(remaining - 1)
        .expect("peak minus one");
    let at = probe.reserve_query_memory(1).expect("exact shared limit");
    assert!(matches!(
        probe.reserve_query_memory(1),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(
        runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        u64::try_from(budget).expect("small budget"),
    );
    drop((at, below));
    assert_eq!(
        runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        before
    );
}

/// Refs #1867
#[test]
fn should_release_suspended_invoice_portal_ownership_when_the_portal_retires() {
    // Arrange
    block_on(async {
        let cassie = fixture_with_budget("", NonZeroUsize::new(SHARED_BUDGET));
        let runtime = cassie.runtime();
        let baseline = runtime.snapshot();
        let server = wire::spawn_server(cassie.clone()).await;
        let mut reader = Connection::open(&server).await;
        reader.statement("BEGIN").await;
        let first = first_binary_page(&mut reader).await;
        assert_eq!(
            first.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"2TDDsZ"
        );
        let suspended = runtime.snapshot();
        assert_exact_shared_boundary(&cassie, SHARED_BUDGET);

        // Act
        reader
            .send(vec![
                wire::close_portal_frame("invoice_page"),
                wire::close_statement_frame("invoice_binary"),
                wire::sync_frame(),
            ])
            .await;
        let closed = reader.ready().await;
        let after_close = runtime.snapshot();
        let reopened = first_binary_page(&mut reader).await;
        let before_disconnect = runtime.snapshot();
        drop(reader);
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.snapshot().pgwire.active_sessions != baseline.pgwire.active_sessions {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("session cleanup");
        let retired = runtime.snapshot();

        // Assert
        assert_eq!(
            closed.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"33Z"
        );
        assert_eq!(
            closed.last().map(|(_, body)| body.as_slice()),
            Some(&b"T"[..])
        );
        assert_eq!(after_close.pgwire.portals, baseline.pgwire.portals);
        assert!(
            after_close.query.shared_current_accounted_memory_bytes
                < suspended.query.shared_current_accounted_memory_bytes
        );
        assert_eq!(after_close.runtime.active_operator_workers, 0);
        assert_eq!(
            reopened.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"2TDDsZ"
        );
        assert_eq!(
            before_disconnect.pgwire.portals,
            baseline.pgwire.portals + 1
        );
        assert_eq!(retired.pgwire.portals, baseline.pgwire.portals);
        assert_eq!(
            retired.query.shared_current_accounted_memory_bytes,
            baseline.query.shared_current_accounted_memory_bytes
        );
        assert_eq!(retired.query.current_accounted_memory_bytes, 0);
        assert_eq!(retired.runtime.active_operator_workers, 0);
        assert_eq!(retired.runtime.running_queries, 0);
        let mut following = Connection::open(&server).await;
        assert_eq!(
            wire::data_rows(&following.statement("SELECT COUNT(*) FROM invoice").await),
            text_rows(&[[Some("10")]])
        );
        server.stop().await;
    });
}
