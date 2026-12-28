//! Configured local ordered scratch through ordinary authenticated Execute.

use super::{run_test, Client};
use crate::app::transport::portal::test_hooks::refuse_next_local_sort_workspace;
use crate::app::Cassie;
use crate::config::{CassieRuntimeConfig, PgwireSortSpillLimits};
use crate::shutdown::Shutdown;
use std::fs;
use std::net::SocketAddr;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;

const PORTAL: &[u8] = b"sorted\0";
const STATEMENT: &[u8] = b"ordered_stmt\0";
const QUERY: &str = "SELECT account, message FROM event_sort ORDER BY rank DESC NULLS LAST";
const TWO_KEY_QUERY: &str = "SELECT account, message FROM event_sort ORDER BY message, account";
const ROWS: usize = 24;
type Frame = (u8, Vec<u8>);

async fn execute_unnamed_with_description(client: &mut Client, query: &[u8]) {
    let mut parse = vec![0];
    parse.extend_from_slice(query);
    parse.extend_from_slice(&[0; 2]);
    client.send(b'P', &parse).await;
    client.send(b'B', &[0; 8]).await;
    client.send(b'D', b"P\0").await;
    client.send(b'E', &[0; 5]).await;
    client.send(b'S', &[]).await;
}

/// Refs #1674.
#[test]
fn should_match_fitting_two_key_rows_on_both_wire_protocols() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.execution_result_cache_enabled =
            crate::config::ExecutionResultCacheEnabled::disabled();
        let server = Server::bind_with(config, |directory, config| {
            Cassie::new_local_with_data_dir_and_config(directory, config)
        })
        .await;
        let mut client = server.connect().await;
        client
            .simple(b"CREATE TABLE pairs (id INT, payload TEXT)\0")
            .await;
        assert_complete(&client.through_ready().await, b"CREATE TABLE\0");
        client
            .simple(
                "INSERT INTO pairs VALUES (2, 'a'), (-1, 'a'), (NULL, 'a'), (1, 'aa'), \
                 (3, NULL), (2, 'a'), (-2, '雪'), (2, ''), (2, 'aa'), (2, NULL), \
                 (-2147483648, 'a'), (2147483647, 'a'), (NULL, NULL)\0"
                    .as_bytes(),
            )
            .await;
        assert_complete(&client.through_ready().await, b"INSERT 0 13\0");

        // Act
        let mut results = Vec::new();
        for query in [
            b"SELECT id, payload FROM pairs ORDER BY payload, id\0".as_slice(),
            b"SELECT id, payload FROM pairs ORDER BY payload DESC NULLS LAST, id DESC NULLS FIRST\0",
            b"SELECT id, payload FROM pairs ORDER BY id, payload DESC\0",
            b"SELECT id, payload FROM pairs ORDER BY id DESC NULLS LAST, payload ASC NULLS FIRST\0",
        ] {
            client.simple(query).await;
            let fitting = client.through_ready().await;
            execute_unnamed_with_description(&mut client, query).await;
            let extended_fitting = client.through_ready().await;
            let pressure = refuse_next_local_sort_workspace(&server.cassie);
            let mut retry =
                crate::app::transport::portal::test_hooks::pause_before_sort_retry(&server.cassie);
            client.simple(query).await;
            tokio::select! {
                () = retry.wait() => retry.release(),
                frame = client.read_frame() => panic!("simple returned before scratch retry: {frame:?}"),
            }
            let simple = client.through_ready().await;
            drop(pressure);
            let pressure = refuse_next_local_sort_workspace(&server.cassie);
            let mut retry =
                crate::app::transport::portal::test_hooks::pause_before_sort_retry(&server.cassie);
            execute_unnamed_with_description(&mut client, query).await;
            // Earlier extended responses can be buffered until Sync.
            retry.wait().await;
            retry.release();
            let extended = client.through_ready().await;
            drop(pressure);
            results.push((fitting, simple, extended_fitting, extended));
        }

        // Assert
        for (fitting, simple, extended_fitting, extended) in results {
            assert_complete(&fitting, b"SELECT 13\0");
            assert_eq!(rows(&fitting).len(), 13);
            assert_eq!(simple, fitting);
            assert_eq!(extended, extended_fitting);
            assert_eq!(
                extended[..3]
                    .iter()
                    .map(|frame| frame.0)
                    .collect::<Vec<_>>(),
                *b"12T"
            );
            assert_eq!(&extended[3..], &fitting[1..]);
        }
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

/// Refs #1674.
#[test]
fn should_continue_a_two_key_named_portal_on_its_original_snapshot() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut client = server.connect().await;
        let mut other = server.connect().await;
        let query = b"SELECT account, message FROM event_sort ORDER BY message, account\0";
        other.simple(query).await;
        let expected = rows(&other.through_ready().await);
        client.simple(b"BEGIN\0").await;
        assert_complete(&client.through_ready().await, b"BEGIN\0");
        let mut parse = STATEMENT.to_vec();
        parse.extend_from_slice(query);
        parse.extend_from_slice(&[0; 2]);
        client.send(b'P', &parse).await;
        let mut bind = PORTAL.to_vec();
        bind.extend_from_slice(STATEMENT);
        bind.extend_from_slice(&[0; 6]);
        client.send(b'B', &bind).await;
        client.send(b'S', &[]).await;
        let ready = client.through_ready().await;
        assert_eq!(
            ready.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"12Z"
        );

        // Act
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        let mut retry =
            crate::app::transport::portal::test_hooks::pause_before_sort_retry(&server.cassie);
        send_execute(&mut client, 1).await;
        retry.wait().await;
        other
            .simple(b"INSERT INTO event_sort VALUES (999, 'before-stage', 17)\0")
            .await;
        assert_complete(&other.through_ready().await, b"INSERT 0 1\0");
        retry.release();
        let first = client.through_ready().await;
        drop(pressure);
        let runs = server.run_count();
        other
            .simple(b"INSERT INTO event_sort VALUES (1000, 'after-stage', 17)\0")
            .await;
        assert_complete(&other.through_ready().await, b"INSERT 0 1\0");
        let rest = execute(&mut client, 0).await;
        let fresh = fitting_rows(&mut other, TWO_KEY_QUERY).await;

        // Assert
        assert!(runs > 0);
        assert_eq!(fresh.len(), ROWS + 2);
        assert_eq!(first[0].0, b'D');
        assert_eq!(first[first.len() - 2].0, b's');
        assert_complete(&rest, b"SELECT 23\0");
        assert_eq!([rows(&first), rows(&rest)].concat(), expected);
        assert_eq!(server.run_count(), 0);
        server.stop().await;
    });
}

#[test]
fn should_continue_one_spilled_named_portal_after_an_independent_commit() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        let mut other = server.connect().await;
        let fitting = fitting_rows(&mut other, QUERY).await;
        begin_sorted_portal_with_formats(&mut owner, &[1, 0]).await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        let mut retry =
            crate::app::transport::portal::test_hooks::pause_before_sort_retry(&server.cassie);

        // Act
        send_execute(&mut owner, 1).await;
        retry.wait().await;
        other
            .simple(b"INSERT INTO event_sort VALUES (999, 'after', 17)\0")
            .await;
        assert_complete(&other.through_ready().await, b"INSERT 0 1\0");
        retry.release();
        let first = owner.through_ready().await;
        let runs = server.run_count();
        let last = execute(&mut owner, i32::try_from(ROWS - 1).unwrap()).await;
        let zero = execute(&mut owner, 0).await;
        let fresh = fitting_rows(&mut other, QUERY).await;

        // Assert
        assert!(runs > 0);
        assert_suspended(&first, 1);
        assert_suspended(&last, ROWS - 1);
        assert_eq!(
            zero,
            [(b'C', b"SELECT 0\0".to_vec()), (b'Z', b"T".to_vec())]
        );
        let oracle = fitting
            .iter()
            .map(|row| fitting_mixed_row(row))
            .collect::<Vec<_>>();
        assert_eq!([rows(&first), rows(&last)].concat(), oracle);
        assert_eq!(fresh.len(), ROWS + 1);
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

#[test]
fn should_keep_fitting_named_execute_independent_of_the_spill_owner_limit() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        let mut other = server.connect().await;
        let fitting = fitting_rows(&mut other, QUERY).await;
        let _occupied = server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .unwrap()
            .expect("sole spill owner is occupied");
        begin_sorted_portal(&mut owner).await;
        let scans = server
            .cassie
            .runtime()
            .snapshot()
            .read_paths
            .collection_scans;

        // Act
        let first = execute(&mut owner, 1).await;
        let rest = execute(&mut owner, 0).await;

        // Assert
        assert_suspended(&first, 1);
        assert_eq!([rows(&first), rows(&rest)].concat(), fitting);
        assert_eq!(
            server
                .cassie
                .runtime()
                .snapshot()
                .read_paths
                .collection_scans,
            scans + 1
        );
        assert_eq!(server.run_count(), 0);
        server.stop().await;
    });
}

/// Refs #1674.
#[test]
fn should_preserve_a_live_two_key_owner_given_full_capacity_when_another_portal_executes() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.execution_result_cache_enabled =
            crate::config::ExecutionResultCacheEnabled::disabled();
        let server = Server::bind_with(config, |directory, config| {
            Cassie::new_local_with_data_dir_and_config(directory, config)
        })
        .await;
        let mut owner = server.connect().await;
        let mut fitting = server.connect().await;
        let mut contender = server.connect().await;
        let expected = fitting_rows(&mut fitting, TWO_KEY_QUERY).await;
        begin_portal(&mut owner, TWO_KEY_QUERY, &[]).await;
        begin_portal(&mut fitting, TWO_KEY_QUERY, &[]).await;
        begin_portal(&mut contender, TWO_KEY_QUERY, &[]).await;
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        let first = execute(&mut owner, 1).await;
        drop(pressure);
        let live_runs = server.run_count();
        assert!(live_runs > 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_err());

        // Act
        let scans = server
            .cassie
            .runtime()
            .snapshot()
            .read_paths
            .collection_scans;
        let fitted = execute(&mut fitting, 1).await;
        let fitted_rest = execute(&mut fitting, 0).await;
        let fitting_scans = server
            .cassie
            .runtime()
            .snapshot()
            .read_paths
            .collection_scans
            - scans;
        let limited = fitting_rows(
            &mut fitting,
            "SELECT account, message FROM event_sort ORDER BY message, account LIMIT 2",
        )
        .await;
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        let refused = execute(&mut contender, 1).await;
        drop(pressure);
        let remaining_runs = server.run_count();
        let capacity_held = server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_err();
        let rest = execute(&mut owner, 0).await;

        // Assert
        assert_suspended(&first, 1);
        assert_suspended(&fitted, 1);
        assert_complete(&fitted_rest, b"SELECT 23\0");
        assert_eq!(expected.len(), ROWS);
        assert_eq!([rows(&fitted), rows(&fitted_rest)].concat(), expected);
        assert_eq!(fitting_scans, 1);
        assert_eq!(limited, expected[..2]);
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_error(&refused, b"C54000");
        assert_error(&refused, b"Mpgwire sort spill instance owner limit reached");
        assert_eq!(remaining_runs, live_runs);
        assert!(capacity_held);
        assert_complete(&rest, b"SELECT 23\0");
        assert_eq!([rows(&first), rows(&rest)].concat(), expected);
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

#[test]
fn should_apply_the_spilled_result_row_limit_before_writing_data() {
    run_test(async {
        // Arrange
        let server = Server::bind(Some(ROWS - 1)).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);

        // Act
        let refused = execute(&mut owner, 1).await;

        // Assert
        assert_error(&refused, b"C54000");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(refused.last().unwrap().1.as_slice(), b"E");
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

struct Server {
    cassie: Arc<Cassie>,
    address: SocketAddr,
    password: String,
    shutdown: Arc<Shutdown>,
    task: tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>,
    directory: Directory,
}

impl Server {
    async fn bind(max_rows: Option<usize>) -> Self {
        Self::bind_with(Self::config(max_rows), |directory, config| {
            Cassie::new_local_with_data_dir_and_config(directory, config)
        })
        .await
    }

    fn config(max_rows: Option<usize>) -> CassieRuntimeConfig {
        let mut config = CassieRuntimeConfig {
            password: uuid::Uuid::new_v4().to_string(),
            ..CassieRuntimeConfig::default()
        };
        config.limits.parallel_scan_workers = 1;
        config.limits.query_memory_budget_bytes = 512 * 1024;
        config.limits.pgwire_sort_spill = Some(PgwireSortSpillLimits {
            memory_bytes: NonZeroUsize::new(14 * 1024).unwrap(),
            disk_bytes: NonZeroU64::new(128 * 1024).unwrap(),
            max_owners: NonZeroUsize::new(1).unwrap(),
        });
        if let Some(max_rows) = max_rows {
            config.limits.max_result_rows = max_rows;
        }
        config
    }

    async fn bind_with(
        config: CassieRuntimeConfig,
        open: impl FnOnce(
            &std::path::Path,
            CassieRuntimeConfig,
        ) -> Result<Cassie, cassie_runtime::CassieError>,
    ) -> Self {
        let directory = Directory(
            std::env::temp_dir().join(format!("cassie-local-sort-{}", uuid::Uuid::new_v4())),
        );
        let cassie = Arc::new(open(&directory.0, config.clone()).unwrap());
        cassie.startup().unwrap();
        seed(&cassie);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let password = config.password.clone();
        let shutdown = Arc::new(Shutdown::new());
        let task = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config,
            Arc::clone(&shutdown),
        ));
        Self {
            cassie,
            address,
            password,
            shutdown,
            task,
            directory,
        }
    }

    async fn connect(&self) -> Client {
        Client::connect(self.address, &self.password).await
    }

    fn run_count(&self) -> usize {
        let root = self.directory.0.join("txn/ordered-scratch");
        let owners = match fs::read_dir(root) {
            Ok(owners) => owners,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(error) => panic!("read native ordered scratch directory: {error}"),
        };
        owners
            .flat_map(|owner| fs::read_dir(owner.unwrap().path()).unwrap())
            .filter(|run| {
                let metadata = run.as_ref().unwrap().metadata().unwrap();
                metadata.is_file() && metadata.len() > 0
            })
            .count()
    }

    async fn stop(self) {
        self.shutdown.request();
        self.task.await.unwrap().unwrap();
    }
}

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn seed(cassie: &Cassie) {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE event_sort (account BIGINT NOT NULL, message TEXT NOT NULL, rank BIGINT)",
            vec![],
        )
        .unwrap();
    let wide = "x".repeat(512);
    let scores = [
        None,
        Some(i64::MIN),
        Some(-1),
        Some(0),
        Some(1),
        Some(i64::MAX),
    ];
    let documents = (0..ROWS)
        .map(|index| {
            (
                Some(format!("key-{index:02}")),
                serde_json::json!({
                    "account": index,
                    "message": format!("雪-{index:02}-{wide}"),
                    "rank": scores[index % scores.len()]
                }),
            )
        })
        .collect::<Vec<_>>();
    cassie.midge.put_documents("event_sort", documents).unwrap();
}

async fn fitting_rows(client: &mut Client, sql: &str) -> Vec<Vec<u8>> {
    let mut query = sql.as_bytes().to_vec();
    query.push(0);
    client.simple(&query).await;
    let response = client.through_ready().await;
    let result = rows(&response);
    assert!(response.iter().any(|frame| frame.0 == b'C'), "{response:?}");
    result
}

async fn begin_sorted_portal(client: &mut Client) {
    begin_sorted_portal_with_formats(client, &[]).await;
}

async fn begin_sorted_portal_with_formats(client: &mut Client, formats: &[i16]) {
    begin_portal(client, QUERY, formats).await;
}

async fn begin_portal(client: &mut Client, query: &str, formats: &[i16]) {
    client.simple(b"BEGIN\0").await;
    assert_complete(&client.through_ready().await, b"BEGIN\0");
    prepare_sorted_portal(client, query, formats).await;
}

async fn prepare_sorted_portal(client: &mut Client, query: &str, formats: &[i16]) {
    let mut parse = STATEMENT.to_vec();
    parse.extend_from_slice(query.as_bytes());
    parse.extend_from_slice(&[0; 3]);
    client.send(b'P', &parse).await;
    let mut bind = PORTAL.to_vec();
    bind.extend_from_slice(STATEMENT);
    bind.extend_from_slice(&[0; 4]);
    bind.extend_from_slice(&i16::try_from(formats.len()).unwrap().to_be_bytes());
    for format in formats {
        bind.extend_from_slice(&format.to_be_bytes());
    }
    client.send(b'B', &bind).await;
    let mut describe = vec![b'P'];
    describe.extend_from_slice(PORTAL);
    client.send(b'D', &describe).await;
    client.send(b'S', &[]).await;
    let response = client.through_ready().await;
    assert_eq!(
        response.iter().map(|frame| frame.0).collect::<Vec<_>>(),
        *b"12TZ",
        "{response:?}"
    );
    assert_description(&response[2].1, formats);
}

fn assert_description(body: &[u8], formats: &[i16]) {
    let (count, mut fields) = body.split_at(2);
    assert_eq!(count, i16::to_be_bytes(2));
    for (index, (name, oid)) in [
        (b"account".as_slice(), 20_u32),
        (b"message".as_slice(), 25_u32),
    ]
    .into_iter()
    .enumerate()
    {
        let name_end = fields.iter().position(|byte| *byte == 0).unwrap();
        assert_eq!(&fields[..name_end], name);
        let (metadata, remaining) = fields[name_end + 1..].split_at(18);
        assert_eq!(&metadata[6..10], oid.to_be_bytes());
        let format = formats.get(index).copied().unwrap_or_default();
        assert_eq!(&metadata[16..18], format.to_be_bytes());
        fields = remaining;
    }
    assert_eq!(fields, [0_u8; 0]);
}

fn fitting_mixed_row(text: &[u8]) -> Vec<u8> {
    let (fields, text) = text.split_at(2);
    assert_eq!(fields, i16::to_be_bytes(2));
    let (len, text) = text.split_at(4);
    let len = usize::try_from(i32::from_be_bytes(len.try_into().unwrap())).unwrap();
    let (id, payload) = text.split_at(len);
    let id: i64 = std::str::from_utf8(id).unwrap().parse().unwrap();
    let mut mixed = fields.to_vec();
    mixed.extend_from_slice(&8_i32.to_be_bytes());
    mixed.extend_from_slice(&id.to_be_bytes());
    mixed.extend_from_slice(payload);
    mixed
}

async fn execute(client: &mut Client, count: i32) -> Vec<Frame> {
    send_execute(client, count).await;
    client.through_ready().await
}

async fn send_execute(client: &mut Client, count: i32) {
    let mut body = PORTAL.to_vec();
    body.extend_from_slice(&count.to_be_bytes());
    client.send(b'E', &body).await;
    client.send(b'S', &[]).await;
}

fn rows(messages: &[Frame]) -> Vec<Vec<u8>> {
    messages
        .iter()
        .filter(|frame| frame.0 == b'D')
        .map(|frame| frame.1.clone())
        .collect()
}

fn assert_suspended(messages: &[Frame], count: usize) {
    assert_eq!(
        messages.iter().map(|frame| frame.0).collect::<Vec<_>>(),
        [vec![b'D'; count], vec![b's', b'Z']].concat()
    );
    assert_eq!(messages.last().unwrap().1.as_slice(), b"T");
}

fn assert_complete(messages: &[Frame], expected: &[u8]) {
    assert!(
        messages
            .iter()
            .any(|(tag, body)| *tag == b'C' && body == expected),
        "{messages:?}"
    );
}

fn assert_error(messages: &[Frame], expected: &[u8]) {
    assert!(
        messages.iter().any(|(tag, body)| {
            *tag == b'E' && body.split(|byte| *byte == 0).any(|field| field == expected)
        }),
        "{messages:?}"
    );
}

#[path = "local_sort_spill/two_key_lifecycle.rs"]
mod two_key_lifecycle;

#[cfg(feature = "scratch-held-write-test-hooks")]
#[path = "local_sort_spill/held_writer.rs"]
mod held_writer;

#[test]
fn should_charge_the_retained_native_allowance_to_a_resumed_execute() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        assert_suspended(&execute(&mut owner, 1).await, 1);
        drop(pressure);
        assert!(server.run_count() > 0);
        let _resume_pressure =
            super::super::extended::refuse_sort_spill_resume_exposure_for_test(&server.cassie);

        // Act
        let refused = execute(&mut owner, 0).await;

        // Assert
        assert_error(&refused, b"C54000");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

#[test]
fn should_retire_a_resumed_sort_if_recovery_latches_before_the_page_worker() {
    run_test(async {
        // Arrange
        use super::{Pause, WorkerBoundary};

        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let pressure = refuse_next_local_sort_workspace(&server.cassie);
        assert_suspended(&execute(&mut owner, 1).await, 1);
        drop(pressure);
        assert!(server.run_count() > 0);
        let mut worker = Pause::install(
            &server.cassie,
            "pgwire_sorted_portal_page",
            WorkerBoundary::Before,
        );

        // Act
        send_execute(&mut owner, 1).await;
        worker.wait().await;
        server
            .cassie
            .midge
            .latch_storage_recovery_required_for_test();
        worker.release();
        let refused = owner.through_ready().await;

        // Assert
        assert_error(&refused, b"C58030");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}

#[test]
fn should_keep_a_shared_sort_workspace_refusal_on_the_fitting_path() {
    run_test(async {
        // Arrange
        let mut config = Server::config(None);
        config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(2 * 1024 * 1024);
        config.limits.execution_result_cache_enabled =
            crate::config::ExecutionResultCacheEnabled::disabled();
        let server = Server::bind_with(config, |directory, config| {
            Cassie::new_local_with_data_dir_and_config(directory, config)
        })
        .await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let scans = server
            .cassie
            .runtime()
            .snapshot()
            .read_paths
            .collection_scans;
        let _pressure =
            crate::app::transport::portal::test_hooks::refuse_next_shared_sort_workspace(
                &server.cassie,
            );

        // Act
        let refused = execute(&mut owner, 1).await;

        // Assert
        assert_error(&refused, b"C54000");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(
            server
                .cassie
                .runtime()
                .snapshot()
                .read_paths
                .collection_scans,
            scans + 1
        );
        assert_eq!(server.run_count(), 0);
        server.stop().await;
    });
}

#[test]
fn should_keep_a_declared_result_cap_independent_of_spill_admission() {
    run_test(async {
        // Arrange
        let server = Server::bind(Some(ROWS - 1)).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let occupied = server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .unwrap()
            .unwrap();

        // Act
        let refused = execute(&mut owner, 1).await;

        // Assert
        assert_error(&refused, b"C54000");
        assert_error(&refused, b"Mquery result row limit exceeded: 24 > 23");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        drop(occupied);
        server.stop().await;
    });
}

#[test]
fn should_keep_a_captured_repeatable_read_outside_the_sort_spill_retry() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        owner
            .simple(b"BEGIN ISOLATION LEVEL REPEATABLE READ\0")
            .await;
        assert_complete(&owner.through_ready().await, b"BEGIN\0");
        owner.simple(b"SELECT COUNT(*) FROM event_sort\0").await;
        assert_complete(&owner.through_ready().await, b"SELECT 1\0");
        prepare_sorted_portal(&mut owner, QUERY, &[]).await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        let scans = server
            .cassie
            .runtime()
            .snapshot()
            .read_paths
            .collection_scans;

        // Act
        let refused = execute(&mut owner, 1).await;

        // Assert
        assert_error(&refused, b"C54000");
        assert_eq!(
            server
                .cassie
                .runtime()
                .snapshot()
                .read_paths
                .collection_scans,
            scans + 1
        );
        assert_eq!(server.run_count(), 0);
        server.stop().await;
    });
}

/// Refs #1674.
#[test]
fn should_reclaim_the_native_reader_before_close_complete() {
    run_test(async {
        for query in [QUERY, TWO_KEY_QUERY] {
            // Arrange
            let server = Server::bind(None).await;
            let mut owner = server.connect().await;
            begin_portal(&mut owner, query, &[]).await;
            let _pressure = refuse_next_local_sort_workspace(&server.cassie);
            assert_suspended(&execute(&mut owner, 1).await, 1);
            assert!(server.run_count() > 0);

            // Act
            owner.send(b'C', b"Psorted\0").await;
            owner.send(b'H', &[]).await;
            let closed = owner.read_frame().await;
            let runs_at_close = server.run_count();
            let released_at_close = server
                .cassie
                .runtime()
                .try_acquire_pgwire_sort_spill()
                .is_ok();
            owner.send(b'S', &[]).await;
            let ready = owner.through_ready().await;

            // Assert
            assert_eq!(closed, (b'3', vec![]));
            assert_eq!(runs_at_close, 0, "{query}");
            assert!(released_at_close, "{query}");
            assert_eq!(ready, [(b'Z', b"T".to_vec())]);
            server.stop().await;
        }
    });
}

/// Refs #1674.
#[test]
fn should_release_a_suspended_sort_before_reusing_a_disconnected_listener_slot() {
    run_test(async {
        for query in [QUERY, TWO_KEY_QUERY] {
            // Arrange
            use super::{Pause, WorkerBoundary};
            let mut config = Server::config(None);
            config.limits.pgwire_max_connections = 1;
            let server = Server::bind_with(config, |directory, config| {
                Cassie::new_local_with_data_dir_and_config(directory, config)
            })
            .await;
            let mut owner = server.connect().await;
            begin_portal(&mut owner, query, &[]).await;
            let _pressure = refuse_next_local_sort_workspace(&server.cassie);
            let mut worker = Pause::install(
                &server.cassie,
                "pgwire_extended_query",
                WorkerBoundary::Before,
            );
            send_execute(&mut owner, 1).await;
            let slots = worker.wait().await.unwrap().upgrade().unwrap();
            worker.release();
            assert_suspended(&owner.through_ready().await, 1);
            assert!(server.run_count() > 0);

            // Act
            drop(owner);
            let permit = slots.acquire().await.unwrap();

            // Assert
            assert_eq!(permit.num_permits(), 1);
            assert_eq!(server.run_count(), 0);
            assert!(server
                .cassie
                .runtime()
                .try_acquire_pgwire_sort_spill()
                .is_ok());
            drop(permit);
            server.stop().await;
        }
    });
}

#[test]
fn should_reclaim_a_sorted_portal_if_a_resumed_datarow_write_fails() {
    run_test(async {
        // Arrange
        let server = Server::bind(None).await;
        let mut owner = server.connect().await;
        begin_sorted_portal(&mut owner).await;
        let _pressure = refuse_next_local_sort_workspace(&server.cassie);
        assert_suspended(&execute(&mut owner, 1).await, 1);
        assert!(server.run_count() > 0);
        let _failed_writer =
            super::super::extended::fail_sort_spill_row_write_for_test(&server.cassie);

        // Act
        let refused = execute(&mut owner, 1).await;

        // Assert
        assert_error(&refused, b"C08P01");
        assert_eq!(
            refused.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            *b"EZ"
        );
        assert_eq!(server.run_count(), 0);
        assert!(server
            .cassie
            .runtime()
            .try_acquire_pgwire_sort_spill()
            .is_ok());
        server.stop().await;
    });
}
