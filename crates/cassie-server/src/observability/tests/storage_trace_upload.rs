use super::{
    assert_joined, assert_private_storage_spans, assert_statement_attributes, commits_under,
    export_traces, links_to, runtime, statements, subscriber_test_lock, traceparent, Fixture, Span,
    TABLE, VALUE,
};
use cassie::{Cassie, CassieRuntimeConfig};
use cassie_storage::adapter::Midge;
use opentelemetry_proto::tonic::common::v1::any_value::Value as AttributeValue;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_postgres::{NoTls, SimpleQueryMessage};

const PROVIDER_BUCKET: &str = "private_wal_trace_bucket";
const PROVIDER_PREFIX: &str = "private_wal_trace_namespace";
const UPLOAD_DEADLINE: Duration = Duration::from_secs(15);

/// Refs #1614
#[test]
fn should_link_a_delayed_wal_upload_to_its_acknowledged_pgwire_commit() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let directory =
        std::env::temp_dir().join(format!("cassie-cloud-trace-{}", uuid::Uuid::new_v4()));

    // Act
    let (exports, acknowledged_at) = runtime.block_on(export_traces(1.0, true, async {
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
    let commits = commits_under(&exports, insert);
    let [commit] = commits.as_slice() else {
        panic!("expected one INSERT commit, received {}", commits.len());
    };
    assert_eq!(commit.trace_id, insert.trace_id);
    assert_eq!(
        text_attribute(commit, "midge.durability"),
        Some("cloud_async")
    );
    assert!(commit.end_time_unix_nano <= acknowledged_at);
    assert_delayed_upload(&exports, commit, acknowledged_at);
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

async fn upload_after_client_ack(directory: &Path) -> u64 {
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
    let acknowledged_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let acknowledged_at = u64::try_from(acknowledged_at).unwrap();
    let waiting = midge.cloud_wal_trace_metrics_for_test().unwrap();
    assert!(waiting.current_sequence > before.current_sequence);
    assert_eq!(
        waiting.wal_cloud_durable_seq, before.wal_cloud_durable_seq,
        "the cloud WAL frontier must stay at the setup boundary through the INSERT acknowledgement"
    );
    assert!(waiting.wal_cloud_durable_seq < waiting.current_sequence);
    assert!(waiting.wal_pending_writes > 0);

    // This is the first request to seal the acknowledged write's WAL segment.
    let durability_store = Arc::clone(&midge);
    let durable = tokio::task::spawn_blocking(move || {
        durability_store.wait_cloud_wal_for_trace_test(waiting.current_sequence, UPLOAD_DEADLINE)
    })
    .await
    .unwrap()
    .expect("request the covering WAL seal");
    assert!(
        durable,
        "the simulated provider did not confirm the requested WAL upload"
    );

    drop(client);
    driver.await.unwrap().expect("close stock pgwire client");
    fixture.cassie.shutdown();
    fixture.stop().await;
    midge.shutdown_owned_for_test(UPLOAD_DEADLINE).unwrap();
    acknowledged_at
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

fn assert_delayed_upload(exports: &[Span], commit: &Span, acknowledged_at: u64) {
    let uploads = exports
        .iter()
        .filter(|span| span.name == "midge.cloud.upload" && links_to(span, commit))
        .collect::<Vec<_>>();
    let [upload] = uploads.as_slice() else {
        panic!("expected one linked upload, received {}", uploads.len());
    };
    assert_eq!(upload.parent_span_id.len(), 0);
    assert_ne!(upload.trace_id, commit.trace_id);
    assert!(upload.links.iter().all(|link| link.attributes.is_empty()));
    assert!(upload.start_time_unix_nano >= acknowledged_at);
    assert_ne!(
        upload.status.as_ref().map(|status| status.code),
        Some(StatusCode::Error as i32)
    );
    assert_eq!(
        text_attribute(upload, "midge.cloud.object_kind"),
        Some("wal")
    );
    for key in ["midge.cloud.bytes", "midge.cloud.commits"] {
        assert!(
            matches!(attribute(upload, key), Some(AttributeValue::IntValue(value)) if *value > 0),
            "expected positive numeric {key}"
        );
    }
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
