use super::{
    assert_joined, assert_private_storage_spans, assert_statement_attributes, commits_under,
    export_traces, runtime, statements, subscriber_test_lock, traceparent, Fixture, Span, TABLE,
    VALUE,
};
use cassie::{Cassie, CassieRuntimeConfig};
use cassie_storage::adapter::Midge;
use opentelemetry_proto::tonic::common::v1::any_value::Value as AttributeValue;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_postgres::{NoTls, SimpleQueryMessage};

const PROVIDER_BUCKET: &str = "private_wal_trace_bucket";
const PROVIDER_PREFIX: &str = "private_wal_trace_namespace";
const UPLOAD_DEADLINE: Duration = Duration::from_secs(15);
// The per-segment CommitLinks bound in published Midge 0.11.10.
const MAX_LINKS_PER_SEGMENT: usize = 128;

#[derive(Clone, Copy)]
struct SealWindow {
    acknowledged_at: u64,
    requested_at: u64,
    confirmed_at: u64,
    pending_commits: usize,
}

impl SealWindow {
    fn covers(self, start_time: u64) -> bool {
        (self.requested_at..=self.confirmed_at).contains(&start_time)
    }
}

/// Refs #1614
#[test]
fn should_link_a_delayed_wal_upload_to_its_acknowledged_pgwire_commit() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let directory =
        std::env::temp_dir().join(format!("cassie-cloud-trace-{}", uuid::Uuid::new_v4()));

    // Act
    let (exports, seal) = runtime.block_on(export_traces(1.0, true, async {
        tokio::time::timeout(UPLOAD_DEADLINE * 2, upload_after_client_ack(&directory))
            .await
            .expect("complete the cloud trace fixture")
    }));

    // Assert
    std::fs::remove_dir_all(&directory).unwrap();
    let inserts = statements(&exports, "INSERT");
    let [insert] = inserts.as_slice() else {
        panic!("expected one INSERT span, received {}", inserts.len());
    };
    assert_joined(insert);
    assert_statement_attributes(insert, "INSERT", None);
    validate_delayed_upload(&exports, insert, seal)
        .expect("the delayed WAL upload links its INSERT commits");
    assert_private_storage_spans(&exports);
    let diagnostic = format!("{exports:?}");
    for private in [
        PROVIDER_BUCKET,
        PROVIDER_PREFIX,
        directory.to_str().unwrap(),
    ] {
        assert!(!diagnostic.contains(private));
    }
}

async fn upload_after_client_ack(directory: &Path) -> SealWindow {
    let config = CassieRuntimeConfig {
        password: uuid::Uuid::new_v4().to_string(),
        ..CassieRuntimeConfig::default()
    };
    let midge = Arc::new(
        Midge::new_cloud_simulated_for_wal_trace_test(
            directory,
            &config.database,
            PROVIDER_BUCKET,
            PROVIDER_PREFIX,
        )
        .expect("open seal-on-demand simulated storage"),
    );
    let (setup_complete, completed) = mpsc::channel();
    let startup_storage = Arc::clone(&midge);
    let setup_sealer =
        tokio::task::spawn_blocking(move || seal_setup_wal(&startup_storage, &completed));
    let cassie = Cassie::new_with_test_midge_and_config(Arc::clone(&midge), config.clone())
        .expect("initialize Cassie with simulated storage");
    let fixture = Fixture::serve(cassie, config).await;
    let (client, connection) = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(fixture.address.port())
        .user("root")
        .dbname("postgres")
        .password(&fixture.password)
        .connect(NoTls)
        .await
        .expect("authenticate stock pgwire client");
    let driver = tokio::spawn(connection);
    client
        .batch_execute(&format!(
            "CREATE TABLE {TABLE} (id INT PRIMARY KEY, v TEXT)"
        ))
        .await
        .expect("create the traced table");
    let completion = setup_complete.send(());
    setup_sealer.await.expect("join the setup WAL sealer");
    completion.expect("hand the setup WAL boundary to its sealer");
    let before = midge.cloud_wal_trace_metrics_for_test().unwrap();
    assert_eq!(
        before.wal_pending_writes, 0,
        "setup must leave an empty WAL segment"
    );

    // Stock simple_query finishes only after it reads ReadyForQuery.
    let answer = client
        .simple_query(&format!(
            "{} INSERT INTO {TABLE} VALUES (1, '{VALUE}')",
            traceparent(true)
        ))
        .await
        .expect("receive INSERT acknowledgement");
    assert!(matches!(
        answer.as_slice(),
        [SimpleQueryMessage::CommandComplete(1)]
    ));
    let acknowledged_at = unix_nanos();
    let waiting = midge.cloud_wal_trace_metrics_for_test().unwrap();
    assert!(waiting.current_sequence > before.current_sequence);
    assert_eq!(
        waiting.wal_cloud_durable_seq, before.wal_cloud_durable_seq,
        "the cloud WAL frontier must stay at the setup boundary through the INSERT acknowledgement"
    );
    assert!(waiting.wal_cloud_durable_seq < waiting.current_sequence);
    assert_eq!(
        waiting.wal_current_segment_id,
        before.wal_current_segment_id
    );
    assert!((1..=MAX_LINKS_PER_SEGMENT).contains(&waiting.wal_pending_writes));

    let seal = seal_acknowledged_write(
        &midge,
        acknowledged_at,
        waiting.current_sequence,
        waiting.wal_current_segment_id,
        waiting.wal_pending_writes,
    )
    .await;
    drop(client);
    driver.await.unwrap().expect("close stock pgwire client");
    fixture.cassie.shutdown();
    fixture.stop().await;
    midge.shutdown_owned_for_test(UPLOAD_DEADLINE).unwrap();
    seal
}

async fn seal_acknowledged_write(
    midge: &Arc<Midge>,
    acknowledged_at: u64,
    sequence: u64,
    segment: u64,
    pending_commits: usize,
) -> SealWindow {
    // This is the first request to seal the acknowledged write's WAL segment.
    let durability_store = Arc::clone(midge);
    let (requested_at, durable) = tokio::task::spawn_blocking(move || {
        let requested_at = unix_nanos();
        durability_store
            .wait_cloud_wal_for_trace_test(sequence, UPLOAD_DEADLINE)
            .map(|durable| (requested_at, durable))
    })
    .await
    .unwrap()
    .expect("request the covering WAL seal");
    assert!(
        durable,
        "the simulated provider did not confirm the requested WAL upload"
    );
    let confirmed_at = unix_nanos();
    assert!(requested_at >= acknowledged_at && confirmed_at >= requested_at);
    let sealed = midge.cloud_wal_trace_metrics_for_test().unwrap();
    assert!(sealed.wal_current_segment_id > segment);
    assert!(sealed.wal_cloud_durable_seq >= sequence);
    assert_eq!(sealed.wal_pending_writes, 0);
    SealWindow {
        acknowledged_at,
        requested_at,
        confirmed_at,
        pending_commits,
    }
}

fn unix_nanos() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    )
    .unwrap()
}

// Startup and DDL wait for durable WAL on their own, including on reopen.
// Seal only observed setup work, then drain and exit at the fixture's signal.
fn seal_setup_wal(midge: &Midge, completed: &mpsc::Receiver<()>) {
    let deadline = Instant::now() + UPLOAD_DEADLINE * 2;
    let mut setup_complete = false;
    loop {
        if !setup_complete {
            match completed.try_recv() {
                Ok(()) => setup_complete = true,
                Err(mpsc::TryRecvError::Empty) => (),
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "simulated setup WAL did not become durable"
        );
        let progress = midge
            .cloud_wal_trace_metrics_for_test()
            .expect("read startup WAL metrics");
        let durable = progress.wal_cloud_durable_seq >= progress.current_sequence
            || ((setup_complete || progress.wal_pending_writes > 0)
                && midge
                    .wait_cloud_wal_for_trace_test(
                        progress.current_sequence,
                        remaining.min(UPLOAD_DEADLINE),
                    )
                    .expect("seal an observed setup WAL sequence"));
        if setup_complete && durable {
            return;
        }
        std::thread::yield_now();
    }
}

type SpanIdentity<'a> = (&'a [u8], &'a [u8]);

fn logged_insert_commits<'a>(
    exports: &'a [Span],
    insert: &Span,
    seal: SealWindow,
) -> Result<BTreeSet<SpanIdentity<'a>>, String> {
    let commits = commits_under(exports, insert);
    let mut all = BTreeSet::new();
    let mut logged = BTreeSet::new();
    for commit in commits {
        let identity = (commit.trace_id.as_slice(), commit.span_id.as_slice());
        if commit.trace_id != insert.trace_id || commit.span_id.len() != 8 || !all.insert(identity)
        {
            return Err("foreign or duplicate INSERT commit identity".to_owned());
        }
        // Midge instruments even read-only commits. Only successful nonempty
        // CloudAsync transactions contribute one WAL record to this fixture.
        let Some(operations) = integer_attribute(commit, "midge.batch.operations") else {
            return Err("INSERT commit lacks its numeric operation count".to_owned());
        };
        if operations == 0 || failed(commit) {
            continue;
        }
        if text_attribute(commit, "midge.durability") != Some("cloud_async")
            || commit.end_time_unix_nano > seal.acknowledged_at
        {
            return Err(
                "logged INSERT commit has unexpected durability or ends after ACK".to_owned(),
            );
        }
        logged.insert(identity);
    }
    if logged.is_empty() || logged.len() != seal.pending_commits {
        return Err(format!(
            "expected {} pending INSERT WAL records, exported {} write commits across {} commit children",
            seal.pending_commits, logged.len(), all.len()
        ));
    }
    Ok(logged)
}

fn validate_delayed_upload(
    exports: &[Span],
    insert: &Span,
    seal: SealWindow,
) -> Result<(), String> {
    let expected = logged_insert_commits(exports, insert, seal)?;
    // Select the explicit seal window independently of the expected links.
    // Also inspect uploads claiming any INSERT-trace link outside that window.
    let uploads = exports
        .iter()
        .filter(|span| {
            span.name == "midge.cloud.upload"
                && ((seal.covers(span.start_time_unix_nano)
                    && text_attribute(span, "midge.cloud.object_kind") == Some("wal"))
                    || span
                        .links
                        .iter()
                        .any(|link| link.trace_id == insert.trace_id))
        })
        .collect::<Vec<_>>();
    let [upload] = uploads.as_slice() else {
        return Err(format!(
            "expected one upload for the isolated seal, observed {}",
            uploads.len()
        ));
    };
    if !upload.parent_span_id.is_empty()
        || upload.trace_id == insert.trace_id
        || upload.trace_id.len() != 16
        || failed(upload)
        || text_attribute(upload, "midge.cloud.object_kind") != Some("wal")
        || !seal.covers(upload.start_time_unix_nano)
    {
        return Err(
            "expected a successful independent WAL upload root in the requested seal window"
                .to_owned(),
        );
    }
    let declared = integer_attribute(upload, "midge.cloud.commits");
    if declared.and_then(|count| usize::try_from(count).ok()) != Some(expected.len())
        || integer_attribute(upload, "midge.cloud.bytes").unwrap_or(0) == 0
    {
        return Err(format!(
            "expected {} covered INSERT WAL commits and positive upload bytes, reported commit count {declared:?}",
            expected.len()
        ));
    }
    let mut linked = BTreeSet::new();
    for link in &upload.links {
        if !link.attributes.is_empty() || link.dropped_attributes_count != 0 {
            return Err("WAL upload link carried attributes".to_owned());
        }
        if !linked.insert((link.trace_id.as_slice(), link.span_id.as_slice())) {
            return Err("duplicate WAL upload link".to_owned());
        }
    }
    if upload.dropped_links_count != 0 || linked != expected {
        return Err(format!(
            "WAL upload link set differs from INSERT write commits ({} links, {} expected, {} dropped)",
            linked.len(), expected.len(), upload.dropped_links_count
        ));
    }
    Ok(())
}

fn failed(span: &Span) -> bool {
    span.status
        .as_ref()
        .is_some_and(|status| status.code == StatusCode::Error as i32)
        || attribute(span, "error.type").is_some()
}

fn integer_attribute(span: &Span, key: &str) -> Option<u64> {
    let AttributeValue::IntValue(value) = attribute(span, key)? else {
        return None;
    };
    u64::try_from(*value).ok()
}

fn attribute<'a>(span: &'a Span, key: &str) -> Option<&'a AttributeValue> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}

fn text_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    match attribute(span, key) {
        Some(AttributeValue::StringValue(value)) => Some(value),
        _ => None,
    }
}

/// Refs #1614
#[test]
fn should_require_the_complete_insert_commit_link_set() {
    use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
    use opentelemetry_proto::tonic::trace::v1::span::Link;

    // Arrange
    let attribute = |key: &str, value| KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue { value: Some(value) }),
        ..KeyValue::default()
    };
    let insert = Span {
        trace_id: vec![1; 16],
        span_id: vec![1; 8],
        ..Span::default()
    };
    let commit = |id, operations| Span {
        trace_id: insert.trace_id.clone(),
        span_id: vec![id; 8],
        parent_span_id: insert.span_id.clone(),
        name: "midge.commit".to_owned(),
        end_time_unix_nano: 10,
        attributes: vec![
            attribute(
                "midge.batch.operations",
                AttributeValue::IntValue(operations),
            ),
            attribute(
                "midge.durability",
                AttributeValue::StringValue("cloud_async".to_owned()),
            ),
        ],
        ..Span::default()
    };
    let commits = [commit(2, 4), commit(3, 5), commit(4, 0)];
    let link = |trace, span| Link {
        trace_id: vec![trace; 16],
        span_id: vec![span; 8],
        ..Link::default()
    };
    let seal = SealWindow {
        acknowledged_at: 10,
        requested_at: 11,
        confirmed_at: 20,
        pending_commits: 2,
    };
    let cases = [
        (vec![link(1, 3), link(1, 2)], true),
        (vec![link(1, 2)], false),
        (vec![link(1, 2), link(1, 2)], false),
        (vec![link(1, 2), link(1, 4)], false),
        (vec![link(1, 2), link(8, 3)], false),
        (vec![link(1, 2), link(1, 3), link(8, 4)], false),
    ];

    // Act
    let accepted = cases.each_ref().map(|(links, _)| {
        let upload = Span {
            trace_id: vec![9; 16],
            span_id: vec![8; 8],
            name: "midge.cloud.upload".to_owned(),
            start_time_unix_nano: 12,
            links: links.clone(),
            attributes: vec![
                attribute(
                    "midge.cloud.object_kind",
                    AttributeValue::StringValue("wal".to_owned()),
                ),
                attribute("midge.cloud.bytes", AttributeValue::IntValue(24)),
                attribute("midge.cloud.commits", AttributeValue::IntValue(2)),
            ],
            ..Span::default()
        };
        let mut exports = commits.to_vec();
        exports.push(upload);
        validate_delayed_upload(&exports, &insert, seal).is_ok()
    });

    // Assert
    assert_eq!(accepted, cases.map(|(_, accepted)| accepted));
}
