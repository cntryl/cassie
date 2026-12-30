use super::prepared_trace::{bind, execute, frame, parse, sync, tags, Fixture, Wire};
use super::{
    assert_statement_attributes, export_traces, subscriber_test_lock, text_attributes, Arc, Span,
};
use std::time::Duration;

#[path = "storage_trace_upload.rs"]
mod upload;

const PARENT_TRACE: u128 = 0x4441;
const PARENT_SPAN: u64 = 0x4442;
const TABLE: &str = "private_storage_trace_table";
const VALUE: &str = "private_storage_trace_value";

/// Every attribute a storage span may carry. None holds a key, name or value.
const STORAGE_ATTRIBUTES: [&str; 15] = [
    "error.type",
    "midge.batch.bytes",
    "midge.batch.operations",
    "midge.cloud.bytes",
    "midge.cloud.commits",
    "midge.cloud.object_kind",
    "midge.column_family.id",
    "midge.compaction.bytes_read",
    "midge.compaction.bytes_written",
    "midge.compaction.input_files",
    "midge.compaction.job_id",
    "midge.compaction.target_level",
    "midge.durability",
    "midge.flush.bytes",
    "midge.sst.files_written",
];

fn traceparent(sampled: bool) -> String {
    format!(
        "/*traceparent='00-{PARENT_TRACE:032x}-{PARENT_SPAN:016x}-{:02x}'*/",
        u8::from(sampled)
    )
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn query(sql: &str) -> Vec<u8> {
    frame(b'Q', format!("{sql}\0").as_bytes())
}

async fn simple(wire: &mut Wire, sql: &str) -> Vec<u8> {
    tags(&wire.cycle(&[query(sql)]).await)
}

async fn succeed(wire: &mut Wire, sql: &str) {
    let received = simple(wire, sql).await;
    assert!(!received.contains(&b'E'), "{sql}: {received:?}");
}

async fn copy_in(wire: &mut Wire, sql: &str, rows: &str) -> Vec<u8> {
    wire.write(&[query(sql)]).await;
    assert_eq!(wire.read().await.0, b'G');
    wire.write(&[frame(b'd', rows.as_bytes()), frame(b'c', &[])])
        .await;
    tags(&wire.read_until_ready().await)
}

fn statements<'a>(exports: &'a [Span], operation: &str) -> Vec<&'a Span> {
    exports
        .iter()
        .filter(|span| {
            span.name.starts_with("pgwire.")
                && text_attributes_of_text(span).contains(&("db.operation.name", operation))
        })
        .collect()
}

fn text_attributes_of_text(span: &Span) -> Vec<(&str, &str)> {
    if span.name == "pgwire.response.write" {
        Vec::new()
    } else {
        text_attributes(span)
    }
}

fn commits_under<'a>(exports: &'a [Span], parent: &Span) -> Vec<&'a Span> {
    exports
        .iter()
        .filter(|span| span.name == "midge.commit" && span.parent_span_id == parent.span_id)
        .collect()
}

fn links_to(span: &Span, target: &Span) -> bool {
    span.links
        .iter()
        .any(|link| link.span_id == target.span_id && link.trace_id == target.trace_id)
}

fn assert_joined(span: &Span) {
    assert_eq!(span.trace_id, PARENT_TRACE.to_be_bytes(), "{}", span.name);
    assert_eq!(span.parent_span_id, PARENT_SPAN.to_be_bytes());
}

fn assert_private_storage_spans(exports: &[Span]) {
    let diagnostic = format!("{exports:?}");
    assert!(!diagnostic.contains(TABLE));
    assert!(!diagnostic.contains(VALUE));
    assert!(!diagnostic.contains("traceparent"));
    for span in exports
        .iter()
        .filter(|span| span.name.starts_with("midge."))
    {
        assert!(span.events.is_empty(), "{}", span.name);
        for attribute in &span.attributes {
            assert!(
                STORAGE_ATTRIBUTES.contains(&attribute.key.as_str()),
                "{} exported {}",
                span.name,
                attribute.key
            );
        }
    }
}

async fn session(run: &[&str]) -> (Fixture, Wire) {
    let fixture = Fixture::start().await;
    let mut wire = fixture.connect().await;
    for sql in run {
        succeed(&mut wire, sql).await;
    }
    (fixture, wire)
}

#[test]
fn should_export_the_storage_commit_beneath_simple_or_prepared_updates() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(1.0, true, async {
        let (fixture, mut wire) = session(&[
            &format!("CREATE TABLE {TABLE} (id INT, v TEXT)"),
            &format!("INSERT INTO {TABLE} VALUES (1, 'old')"),
        ])
        .await;
        let update = format!("UPDATE {TABLE} SET v = '{VALUE}' WHERE id = 1");
        succeed(&mut wire, &format!("{} {update}", traceparent(true))).await;
        let messages = wire
            .cycle(&[
                parse("update", &update),
                bind("", "update", None),
                execute("", 0),
                sync(),
            ])
            .await;
        assert_eq!(tags(&messages), b"12CZ");
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    let updates = statements(&exports, "UPDATE");
    assert_eq!(updates.len(), 2);
    assert_joined(updates[0]);
    assert_eq!(updates[1].name, "pgwire.execute");
    for update in updates {
        assert_statement_attributes(update, "UPDATE", None);
        let commits = commits_under(&exports, update);
        assert!(
            !commits.is_empty(),
            "no storage commit under {}",
            update.name
        );
        assert!(commits
            .iter()
            .all(|commit| commit.trace_id == update.trace_id));
    }
    assert_private_storage_spans(&exports);
}

/// The tag of an implicit transaction waits for its commit, and is still a
/// phase of the statement.
#[test]
fn should_write_the_tag_of_an_autocommit_write_beneath_its_statement() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, answers) = runtime.block_on(export_traces(1.0, true, async {
        let (fixture, mut wire) =
            session(&[&format!("CREATE TABLE {TABLE} (id INT, v TEXT)")]).await;
        let insert = format!("INSERT INTO {TABLE} VALUES (1, '{VALUE}')");
        let answers = [
            simple(&mut wire, &insert).await,
            simple(&mut wire, &format!("{insert} RETURNING id")).await,
        ];
        drop(wire);
        fixture.stop().await;
        answers
    }));

    // Assert
    assert_eq!(answers, [b"CZ".to_vec(), b"TDCZ".to_vec()]);
    let inserts = statements(&exports, "INSERT");
    assert_eq!(inserts.len(), 2);
    for insert in inserts {
        let writes = exports
            .iter()
            .filter(|span| {
                span.name == "pgwire.response.write" && span.parent_span_id == insert.span_id
            })
            .collect::<Vec<_>>();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].trace_id, insert.trace_id);
        assert!(writes[0].end_time_unix_nano <= insert.end_time_unix_nano);
        assert_ne!(commits_under(&exports, insert).len(), 0);
    }
    assert_private_storage_spans(&exports);
}

#[test]
fn should_link_one_commit_to_every_statement_it_serves() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(1.0, true, async {
        let (fixture, mut wire) =
            session(&[&format!("CREATE TABLE {TABLE} (id INT, v TEXT)")]).await;
        succeed(
            &mut wire,
            &format!(
                "INSERT INTO {TABLE} VALUES (1, 'a'); UPDATE {TABLE} SET v = 'b' WHERE id = 1"
            ),
        )
        .await;
        succeed(&mut wire, "BEGIN").await;
        succeed(&mut wire, &format!("INSERT INTO {TABLE} VALUES (2, 'c')")).await;
        succeed(&mut wire, &format!("DELETE FROM {TABLE} WHERE id = 1")).await;
        let copy = format!("COPY {TABLE} (id, v) FROM STDIN");
        assert_eq!(copy_in(&mut wire, &copy, "3\td\n").await, b"CZ");
        succeed(&mut wire, &format!("{} COMMIT", traceparent(true))).await;
        drop(wire);
        fixture.stop().await;
    }));

    // Assert: the multi-statement batch commits beneath its last statement.
    let inserts = statements(&exports, "INSERT");
    let batch_update = statements(&exports, "UPDATE")[0];
    assert_ne!(commits_under(&exports, batch_update).len(), 0);
    assert!(links_to(batch_update, inserts[0]));
    // The explicit transaction commits beneath COMMIT, joined to the caller.
    let commit = statements(&exports, "COMMIT")[0];
    assert_joined(commit);
    assert_ne!(commits_under(&exports, commit).len(), 0);
    assert!(links_to(commit, inserts[1]));
    assert!(links_to(commit, statements(&exports, "DELETE")[0]));
    assert!(links_to(commit, statements(&exports, "COPY")[0]));
    assert!(!links_to(commit, inserts[0]));
}

#[test]
fn should_join_every_copy_outcome_to_the_callers_trace() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(1.0, true, async {
        let (fixture, mut wire) =
            session(&[&format!("CREATE TABLE {TABLE} (id INT, v TEXT)")]).await;
        let parent = traceparent(true);
        let copied = copy_in(
            &mut wire,
            &format!("{parent} COPY {TABLE} (id, v) FROM STDIN"),
            &format!("1\t{VALUE}\n"),
        )
        .await;
        assert_eq!(copied, b"CZ");
        succeed(&mut wire, &format!("{parent} COPY {TABLE} TO STDOUT")).await;
        let failed = copy_in(
            &mut wire,
            &format!("{parent} COPY {TABLE} (id, v) FROM STDIN"),
            "not_a_number\tx\n",
        )
        .await;
        assert_eq!(failed, b"EZ");
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    let copies = statements(&exports, "COPY");
    assert_eq!(copies.len(), 3);
    for copy in &copies {
        assert_joined(copy);
    }
    assert_statement_attributes(copies[0], "COPY", None);
    assert_ne!(commits_under(&exports, copies[0]).len(), 0);
    assert_statement_attributes(copies[1], "COPY", None);
    assert_statement_attributes(copies[2], "COPY", Some("22P02"));
    assert_eq!(
        copies[2].status.as_ref().map(|status| status.code),
        Some(super::StatusCode::Error as i32)
    );
    assert_private_storage_spans(&exports);
}

#[test]
fn should_keep_a_callers_sampling_decision_at_a_zero_ratio() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(0.0, true, async {
        let (fixture, mut wire) = session(&["SELECT 1"]).await;
        succeed(&mut wire, &format!("{} SELECT 2", traceparent(false))).await;
        succeed(&mut wire, &format!("{} SELECT 3", traceparent(true))).await;
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    let selects = statements(&exports, "SELECT");
    assert_eq!(selects.len(), 1);
    assert_joined(selects[0]);
}

#[test]
fn should_leave_out_storage_spans_when_they_are_turned_off() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(1.0, false, async {
        let (fixture, wire) = session(&[
            &format!("CREATE TABLE {TABLE} (id INT)"),
            &format!("INSERT INTO {TABLE} VALUES (1)"),
        ])
        .await;
        drop(wire);
        fixture.stop().await;
    }));

    // Assert
    assert_eq!(statements(&exports, "INSERT").len(), 1);
    assert!(exports.iter().all(|span| !span.name.starts_with("midge.")));
}

#[test]
fn should_give_startup_recovery_its_own_root_above_its_commits() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();

    // Act
    let (exports, ()) = runtime.block_on(export_traces(1.0, true, async {
        let cassie = Arc::new(
            cassie::Cassie::new_in_memory_with_config(cassie::CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..cassie::CassieRuntimeConfig::default()
            })
            .unwrap(),
        );
        super::startup_recovery(|| cassie.startup()).unwrap();
    }));

    // Assert
    let recovery = exports
        .iter()
        .find(|span| span.name == "cassie.startup_recovery")
        .expect("startup recovery span");
    assert_eq!(recovery.parent_span_id.len(), 0);
    assert_ne!(commits_under(&exports, recovery).len(), 0);
}

/// Midge holds a disk-backed engine's last commit span until the next write,
/// so this needs local storage.
#[test]
fn should_export_an_idle_servers_last_commit_without_another_write() {
    let _subscriber_lock = subscriber_test_lock();

    // Arrange
    let runtime = runtime();
    let directory = std::env::temp_dir().join(format!("cassie-trace-{}", uuid::Uuid::new_v4()));

    // Act
    let (exports, live) = runtime.block_on(export_traces(1.0, true, async {
        let fixture = Fixture::start_local(&directory).await;
        let mut wire = fixture.connect().await;
        succeed(&mut wire, &format!("CREATE TABLE {TABLE} (id INT)")).await;
        succeed(&mut wire, &format!("INSERT INTO {TABLE} VALUES (1)")).await;
        // The engine stays open and idle while the exporter's batch delay passes.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let live = super::received_so_far();
        drop(wire);
        fixture.stop().await;
        live
    }));
    std::fs::remove_dir_all(&directory).unwrap();

    // Assert
    let insert = statements(&exports, "INSERT")[0];
    assert!(live.iter().any(|span| span.span_id == insert.span_id));
    let commits = commits_under(&exports, insert).len();
    assert!(commits > 0);
    assert_eq!(commits_under(&live, insert).len(), commits);
}
