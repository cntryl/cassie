//! Worker counts of a repeated prepared statement, with the real connection task.

use super::{assert_idle, run_test, send_bind, send_parameter_parse, Client, WireHarness};
use crate::app::Cassie;
use crate::pgwire::connection::worker_lease::spawned_for_test;

fn started(cassie: &Cassie, name: &str) -> u64 {
    let counters = cassie.runtime().snapshot().pgwire.blocking_started_total;
    counters.get(name).copied().unwrap_or_default()
}

/// Prepares `sql` as a driver does: Parse, then Sync.
async fn prepare(client: &mut Client, sql: &[u8]) {
    send_parameter_parse(client, sql, &[]).await;
    client.send(b'S', &[]).await;
    let frames = client.through_ready().await;
    assert!(frames.iter().all(|(tag, _)| *tag != b'E'), "{frames:?}");
}

/// One request of libpq: Bind with a result format, Describe, Execute, Sync.
async fn request(client: &mut Client) -> Vec<(u8, Vec<u8>)> {
    send_bind(client, &[], &[], &[0]).await;
    client.send(b'D', b"P\0").await;
    client.send(b'E', &[0; 5]).await;
    client.send(b'S', &[]).await;
    client.through_ready().await
}

/// The first column of each row, as text.
fn values(frames: &[(u8, Vec<u8>)]) -> Vec<String> {
    assert!(frames.iter().all(|(tag, _)| *tag != b'E'), "{frames:?}");
    frames
        .iter()
        .filter(|(tag, _)| *tag == b'D')
        .map(|(_, body)| String::from_utf8(body[6..].to_vec()).unwrap())
        .collect()
}

fn has_error(frames: &[(u8, Vec<u8>)], code: &[u8]) -> bool {
    frames
        .iter()
        .any(|(tag, body)| *tag == b'E' && body.split(|byte| *byte == 0).any(|field| field == code))
}

fn execute(harness: &WireHarness, statements: &[&str]) {
    for sql in statements {
        harness.query(sql).expect(sql);
    }
}

/// Refs #1864
#[test]
fn should_describe_an_unchanged_prepared_read_once() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(&harness, &["INSERT INTO wire_commit_rows VALUES (7)"]);
        prepare(&mut client, b"SELECT id FROM wire_commit_rows").await;
        let first = request(&mut client).await;
        let before = started(&harness.cassie, "pgwire_describe");

        // Act
        let second = request(&mut client).await;

        // Assert
        assert_eq!(started(&harness.cassie, "pgwire_describe"), before);
        assert_eq!(values(&second), ["7"]);
        assert_eq!(first, second);
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_keep_the_description_of_a_prepared_read_across_row_commits() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        prepare(&mut client, b"SELECT id FROM wire_commit_rows ORDER BY id").await;
        let empty = request(&mut client).await;
        let before = started(&harness.cassie, "pgwire_describe");

        // Act
        execute(&harness, &["INSERT INTO wire_commit_rows VALUES (1), (2)"]);
        let filled = request(&mut client).await;

        // Assert
        assert_eq!(started(&harness.cassie, "pgwire_describe"), before);
        assert_eq!(values(&empty), Vec::<String>::new());
        assert_eq!(values(&filled), ["1", "2"]);
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_describe_a_prepared_read_again_given_another_search_path() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(
            &harness,
            &[
                "CREATE SCHEMA other_path",
                "CREATE TABLE public.path_rows (id INT)",
                "CREATE TABLE other_path.path_rows (id INT)",
                "INSERT INTO public.path_rows VALUES (1)",
                "INSERT INTO other_path.path_rows VALUES (2)",
            ],
        );
        prepare(&mut client, b"SELECT id FROM path_rows").await;
        let public = request(&mut client).await;
        let before = started(&harness.cassie, "pgwire_describe");

        // Act
        client
            .simple(b"SET search_path TO other_path, public\0")
            .await;
        assert_idle(&client.through_ready().await);
        let other = request(&mut client).await;

        // Assert
        assert!(started(&harness.cassie, "pgwire_describe") > before);
        assert_eq!(values(&public), ["1"]);
        assert_eq!(values(&other), ["2"]);
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_refuse_a_prepared_read_whose_result_type_another_session_changed() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(&harness, &["CREATE TABLE typed_rows (v INT)"]);
        prepare(&mut client, b"SELECT v FROM typed_rows").await;
        let _ = request(&mut client).await;
        let _ = request(&mut client).await;

        // Act
        execute(
            &harness,
            &["DROP TABLE typed_rows", "CREATE TABLE typed_rows (v TEXT)"],
        );
        let changed = request(&mut client).await;

        // Assert
        assert!(has_error(&changed, b"C0A000"), "{changed:?}");
        assert!(changed.iter().all(|(tag, _)| *tag != b'2'), "{changed:?}");
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_describe_a_prepared_read_again_under_uncommitted_schema_changes() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(&harness, &["CREATE TABLE staged_rows (v INT)"]);
        prepare(&mut client, b"SELECT v FROM staged_rows").await;
        let _ = request(&mut client).await;
        for sql in [
            b"BEGIN\0".as_slice(),
            b"DROP TABLE staged_rows\0",
            b"CREATE TABLE staged_rows (v TEXT)\0",
        ] {
            client.simple(sql).await;
            let frames = client.through_ready().await;
            assert!(frames.iter().all(|(tag, _)| *tag != b'E'), "{frames:?}");
        }

        // Act
        let staged = request(&mut client).await;
        client.simple(b"ROLLBACK\0").await;
        assert_idle(&client.through_ready().await);
        let restored = request(&mut client).await;

        // Assert
        assert!(has_error(&staged, b"C0A000"), "{staged:?}");
        assert_eq!(values(&restored), Vec::<String>::new());
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_check_result_formats_against_a_reused_description() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        prepare(&mut client, b"SELECT id FROM wire_commit_rows").await;
        let _ = request(&mut client).await;

        // Act
        send_bind(&mut client, &[], &[], &[0, 0]).await;
        client.send(b'S', &[]).await;
        let refused = client.through_ready().await;

        // Assert
        assert!(has_error(&refused, b"C08P01"), "{refused:?}");
        assert!(refused.iter().all(|(tag, _)| *tag != b'2'), "{refused:?}");
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_start_two_workers_for_a_repeated_prepared_read() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(&harness, &["INSERT INTO wire_commit_rows VALUES (7)"]);
        prepare(&mut client, b"SELECT id FROM wire_commit_rows").await;
        let _ = request(&mut client).await;
        let before = spawned_for_test();
        let planned = started(&harness.cassie, "pgwire_bind_plan");
        let executed = started(&harness.cassie, "pgwire_extended_query");

        // Act
        let read = request(&mut client).await;

        // Assert
        assert_idle(&read);
        assert_eq!(values(&read), ["7"]);
        assert_eq!(started(&harness.cassie, "pgwire_bind_plan"), planned + 1);
        assert_eq!(
            started(&harness.cassie, "pgwire_extended_query"),
            executed + 1
        );
        assert_eq!(spawned_for_test(), before + 2);
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_commit_a_prepared_write_on_its_own_worker() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        prepare(&mut client, b"INSERT INTO wire_commit_rows VALUES (3)").await;
        let before = started(&harness.cassie, "pgwire_implicit_commit");

        // Act
        let written = request(&mut client).await;

        // Assert
        assert_idle(&written);
        assert_eq!(
            started(&harness.cassie, "pgwire_implicit_commit"),
            before + 1
        );
        assert_eq!(
            harness
                .query("SELECT id FROM wire_commit_rows")
                .unwrap()
                .rows(),
            &[vec![crate::types::Value::Int64(3)]]
        );
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_not_reuse_a_description_while_the_transaction_changes_the_catalog() {
    run_test(async {
        // Arrange
        let (harness, _client) = WireHarness::bind(1).await;
        let parsed = crate::sql::parse_statement("SELECT id FROM wire_commit_rows").unwrap();
        let context = || {
            // As an Execute asks: its operation does not own the transaction yet.
            let operation = harness.session.with_new_wire_operation();
            harness.cassie.result_shape_context(&operation, &parsed)
        };
        let committed = context();

        // Act
        execute(&harness, &["BEGIN", "CREATE TABLE staged_shape (id INT)"]);
        let staged = context();
        execute(&harness, &["ROLLBACK"]);
        let restored = context();

        // Assert
        assert!(committed.is_some());
        assert_eq!(staged, None);
        assert!(restored.is_some());
        harness.stop().await;
    });
}

/// Refs #1864
#[test]
fn should_refuse_a_prepared_read_whose_source_a_temporary_table_shadows() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(1).await;
        execute(
            &harness,
            &[
                "CREATE TABLE shadowed_rows (v INT)",
                "INSERT INTO shadowed_rows VALUES (1)",
            ],
        );
        prepare(&mut client, b"SELECT v FROM shadowed_rows").await;
        let permanent = request(&mut client).await;

        // Act
        client
            .simple(b"CREATE TEMP TABLE shadowed_rows (v TEXT)\0")
            .await;
        assert_idle(&client.through_ready().await);
        let shadowed = request(&mut client).await;
        client.simple(b"DROP TABLE pg_temp.shadowed_rows\0").await;
        assert_idle(&client.through_ready().await);
        let restored = request(&mut client).await;

        // Assert
        assert_eq!(values(&permanent), ["1"]);
        assert!(has_error(&shadowed, b"C0A000"), "{shadowed:?}");
        assert_eq!(values(&restored), ["1"]);
        harness.stop().await;
    });
}
