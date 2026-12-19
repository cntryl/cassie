//! A version gate bounds the input work of a payload join.

use cassie_runtime::cache::ExecutionMode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, CassieRuntimeLimits, ExecutionResultCacheEnabled};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const BUDGET: usize = 384 * 1024;
const BODY_BYTES: usize = 16 * 1024;
const SCOPE: &str = "00000000-0000-4000-8000-000000000001";
const READ_VERSION: &str = "
    WITH chosen AS MATERIALIZED (
        SELECT revision FROM payload_versions
        WHERE scope_id = $1::uuid AND fingerprint = $2 AND item_count IS NOT NULL
    )
    SELECT payload FROM (
        SELECT vi.item_id, p.payload
        FROM payload_version_items vi JOIN item_payload_rows p ON p.digest = vi.digest
        WHERE vi.scope_id = $1::uuid AND vi.revision = (SELECT revision FROM chosen)
        UNION ALL
        SELECT NULL::uuid, NULL::jsonb FROM chosen
    ) joined ORDER BY item_id";

struct Fixture {
    cassie: Cassie,
    server: tokio::task::JoinHandle<Result<(), CassieError>>,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

impl Fixture {
    async fn new() -> Self {
        let mut config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            ..CassieRuntimeConfig::default()
        };
        config.limits.query_memory_budget_bytes = BUDGET;
        // Exercise the server's default even when the developer enables vectorized joins.
        config.limits.vectorized_joins_enabled = false;
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory instance");
        cassie.startup().expect("start Cassie");
        for sql in [
            "CREATE TABLE payload_versions (
                scope_id uuid, revision integer, fingerprint text, item_count integer,
                PRIMARY KEY (scope_id, revision), UNIQUE (scope_id, fingerprint)
            )",
            "CREATE TABLE payload_version_items (
                scope_id uuid, revision integer, item_id uuid, digest bytea,
                PRIMARY KEY (scope_id, revision, item_id)
            )",
            "CREATE TABLE item_payload_rows (digest bytea PRIMARY KEY, payload jsonb NOT NULL)",
            "INSERT INTO payload_versions VALUES
                ('00000000-0000-4000-8000-000000000001', 2, 'ready', 2),
                ('00000000-0000-4000-8000-000000000001', 3, 'ready-empty', 0)",
        ] {
            execute_setup(&cassie, sql);
        }
        for id in [2, 1] {
            seed_payload(&cassie, id, 2, 32);
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener(
            listener,
            Arc::new(cassie.clone()),
            config,
        ));
        let socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup(&mut reader, &mut writer).await;
        Self {
            cassie,
            server,
            reader,
            writer,
        }
    }

    fn grow_unrelated_revision(&self) {
        for id in 10..34 {
            seed_payload(&self.cassie, id, 4, BODY_BYTES);
        }
    }

    async fn query(&mut self, frames: Vec<Vec<u8>>) -> Vec<(u8, Vec<u8>)> {
        wire::write_frames(&mut self.writer, frames).await;
        wire::read_frames_until_ready_within(&mut self.reader, Duration::from_secs(5)).await
    }

    async fn version(&mut self, fingerprint: &str) -> Vec<(u8, Vec<u8>)> {
        self.query(vec![
            wire::parse_frame_with_types("", READ_VERSION, &[2950, 25]),
            wire::bind_frame("", "", &[SCOPE, fingerprint]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await
    }

    async fn stop(self) {
        self.server.abort();
        let _ = self.server.await;
    }
}

fn execute_setup(cassie: &Cassie, sql: &str) {
    let session = cassie.create_session("root", None);
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    cassie
        .execute_sql_with_controls(
            &session,
            sql,
            Vec::new(),
            ExecutionMode::SimpleQuery,
            &controls,
        )
        .expect("seed SQL");
}

fn seed_payload(cassie: &Cassie, id: u32, revision: u32, body_bytes: usize) {
    let body = "x".repeat(body_bytes);
    execute_setup(
        cassie,
        &format!(
            r#"INSERT INTO item_payload_rows VALUES
                ('\x{id:04x}'::bytea, '{{"ordinal":{id},"body":"{body}"}}')"#
        ),
    );
    execute_setup(
        cassie,
        &format!(
            r"INSERT INTO payload_version_items VALUES
                ('{SCOPE}', {revision}, '00000000-0000-4000-8000-{id:012x}', '\x{id:04x}'::bytea)"
        ),
    );
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn path_delta(before: &serde_json::Value, after: &serde_json::Value) -> [u64; 4] {
    [
        ("joins", "left_input_rows_total"),
        ("joins", "right_input_rows_total"),
        ("read_paths", "collection_scan_rows"),
        ("read_paths", "index_seek_scans"),
    ]
    .map(|(group, counter)| {
        after[group][counter].as_u64().expect(counter)
            - before[group][counter].as_u64().expect(counter)
    })
}

#[test]
fn should_skip_unrelated_payloads_given_a_missing_revision_with_default_join_settings() {
    runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::new().await;
        let before = fixture.cassie.metrics();
        let small = fixture.version("missing").await;
        let small_work = path_delta(&before, &fixture.cassie.metrics());
        fixture.grow_unrelated_revision();
        let grown_before = fixture.cassie.metrics();

        // Act
        let grown = fixture.version("missing").await;
        let grown_work = path_delta(&grown_before, &fixture.cassie.metrics());
        fixture.stop().await;

        // Assert
        for replies in [&small, &grown] {
            assert_eq!(wire::error_code(replies), None, "{replies:?}");
            assert_eq!(wire::data_rows(replies), Vec::<Vec<Option<String>>>::new());
        }
        assert_eq!(small_work[..2], [0, 0]);
        assert_eq!(grown_work, small_work);
    });
}

#[test]
fn should_return_the_ordered_payload_page_given_a_ready_revision() {
    runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::new().await;
        fixture.grow_unrelated_revision();

        // Act
        let before = fixture.cassie.metrics();
        let populated = fixture.version("ready").await;
        let join_work = path_delta(&before, &fixture.cassie.metrics());
        let empty = fixture.version("ready-empty").await;
        fixture.stop().await;

        // Assert
        assert_eq!(wire::error_code(&populated), None, "{populated:?}");
        assert_eq!(wire::error_code(&empty), None, "{empty:?}");
        assert_eq!(join_work[..2], [2, 2]);
        assert!(
            join_work[3] >= 2,
            "one indexed payload probe per matched link"
        );
        let rows = wire::data_rows(&populated);
        assert_eq!(rows.len(), 3);
        for (id, row) in [1, 2].into_iter().zip(&rows) {
            let payload: serde_json::Value =
                serde_json::from_str(row[0].as_ref().expect("payload")).expect("JSONB result");
            assert_eq!(
                payload,
                serde_json::json!({"ordinal": id, "body": "x".repeat(32)})
            );
        }
        assert_eq!(rows[2], vec![None]);
        assert_eq!(wire::data_rows(&empty), vec![vec![None]]);
    });
}

#[test]
fn should_recover_given_an_over_budget_payload_read() {
    runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::new().await;
        fixture.grow_unrelated_revision();

        // Act
        let error = fixture
            .query(vec![wire::simple_query_frame(
                "SELECT payload FROM item_payload_rows ORDER BY payload",
            )])
            .await;
        let recovered = fixture
            .query(vec![wire::simple_query_frame("SELECT 42")])
            .await;
        fixture.stop().await;

        // Assert
        assert_eq!(wire::error_code(&error).as_deref(), Some("54000"));
        assert_eq!(wire::error_code(&recovered), None);
        assert_eq!(
            wire::data_rows(&recovered),
            vec![vec![Some("42".to_owned())]]
        );
    });
}

#[test]
fn should_read_the_qualified_scalar_table_given_a_same_named_empty_cte() {
    runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::new().await;
        execute_setup(
            &fixture.cassie,
            "CREATE TABLE public.chosen (revision integer)",
        );
        execute_setup(&fixture.cassie, "INSERT INTO public.chosen VALUES (2)");

        // Act
        let replies = fixture
            .query(vec![wire::simple_query_frame(
                "WITH chosen AS MATERIALIZED (
                    SELECT revision FROM payload_versions WHERE revision = -1
                )
                SELECT vi.item_id
                FROM payload_version_items vi JOIN item_payload_rows p ON p.digest = vi.digest
                WHERE vi.revision = (SELECT revision FROM public.chosen)
                ORDER BY vi.item_id",
            )])
            .await;
        fixture.stop().await;

        // Assert
        assert_eq!(wire::error_code(&replies), None, "{replies:?}");
        assert_eq!(
            wire::data_rows(&replies),
            vec![
                vec![Some("00000000-0000-4000-8000-000000000001".to_owned())],
                vec![Some("00000000-0000-4000-8000-000000000002".to_owned())],
            ]
        );
    });
}
