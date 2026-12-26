//! Constraints as they are stored: after a restart, after an older version
//! wrote them, and in replayed events.

use crate::support_sql::{canonical_test_collection, data_dir, new_local_cassie};
use cassie::app::{Cassie, CassieSession, ProjectionReplayBatch, ProjectionReplayEvent};
use std::io::Write;
use std::sync::{Arc, Mutex};

const OK: &str = "ok";

/// A started server over the database in `path`.
fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = new_local_cassie(path).expect("open local Cassie");
    cassie.startup().expect("start local Cassie");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

/// `ok`, or the SQLSTATE that a statement fails with, for each of `statements`.
fn outcomes(cassie: &Cassie, session: &CassieSession, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| {
            cassie
                .execute_sql(session, sql, vec![])
                .map_or_else(|error| error.sql_state().to_owned(), |_| OK.to_owned())
        })
        .collect()
}

/// Writes the stored constraints of `table` with `old` in place of `new`, as an
/// older version left them.
fn store_as(cassie: &Cassie, table: &str, new: &str, old: &str) {
    let table = canonical_test_collection(cassie, table);
    let constraints = cassie
        .midge
        .load_constraints(&table)
        .expect("load the constraints");
    let stored = serde_json::to_string(&constraints).expect("encode the constraints");
    let quoted = format!("\"{new}\"");
    assert!(stored.contains(&quoted), "{stored}");
    let stored = stored.replace(&quoted, &format!("\"{old}\""));
    let mut left = constraints;
    left.clone_from(&serde_json::from_str(&stored).expect("decode the constraints"));
    cassie
        .midge
        .save_constraints(&table, &left)
        .expect("store the constraints");
}

/// Stores `name` as the name of the primary key of `table`.
fn store_primary_key_name(cassie: &Cassie, table: &str, name: &str) {
    let table = canonical_test_collection(cassie, table);
    let mut constraints = cassie
        .midge
        .load_constraints(&table)
        .expect("load the constraints");
    for constraint in constraints.iter_mut().filter(|field| field.primary_key) {
        constraint.primary_key_name = Some(name.to_owned());
    }
    cassie
        .midge
        .save_constraints(&table, &constraints)
        .expect("store the constraints");
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'writer> tracing_subscriber::fmt::MakeWriter<'writer> for Log {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer {
        self.clone()
    }
}

/// Refs #2091. Either startup repairs the constraint, or it names the table and
/// the constraint, in its error or in its log.
#[test]
fn should_repair_or_report_a_stored_check_that_names_no_column_at_startup() {
    for old in ["qty", "amount_before_the_rename"] {
        // Arrange
        let path = data_dir("stale-check-column");
        {
            let (cassie, session) = open(&path);
            let made = outcomes(
                &cassie,
                &session,
                &[
                    r#"CREATE TABLE stale_orders (id INT, "Qty" INT CONSTRAINT qty_ck CHECK ("Qty" > 0))"#,
                ],
            );
            assert_eq!(made, [OK]);
            store_as(&cassie, "stale_orders", "Qty", old);
        }
        let log = Log::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .finish();

        // Act
        let (repaired, reported) = tracing::subscriber::with_default(subscriber, || {
            let cassie = new_local_cassie(&path).expect("open local Cassie");
            if let Err(error) = cassie.startup() {
                (false, error.to_string())
            } else {
                let session = cassie.create_session("tester", None);
                let wrote = outcomes(
                    &cassie,
                    &session,
                    &["INSERT INTO stale_orders VALUES (1, -1)"],
                );
                (wrote == ["23514"], String::new())
            }
        });
        let logged = String::from_utf8_lossy(&log.0.lock().expect("log")).into_owned();

        // Assert
        let named = |text: &str| text.contains("stale_orders") && text.contains("qty_ck");
        assert!(
            repaired || named(&reported) || named(&logged),
            "{old}: neither repaired nor reported: {reported} {logged}"
        );
        let _ = std::fs::remove_dir_all(path);
    }
}

/// Refs #2438.
#[test]
fn should_drop_a_primary_key_that_an_older_version_named_by_both_names() {
    // Arrange
    let path = data_dir("old-primary-key-name");
    {
        let (cassie, session) = open(&path);
        let made = outcomes(
            &cassie,
            &session,
            &[
                "CREATE TABLE by_old (id INT PRIMARY KEY)",
                "CREATE TABLE by_new (id INT PRIMARY KEY)",
            ],
        );
        assert_eq!(made, [OK; 2]);
        for table in ["by_old", "by_new"] {
            store_primary_key_name(&cassie, table, &format!("{table}_id_primary_key"));
        }
    }

    // Act
    let (cassie, session) = open(&path);
    let dropped = outcomes(
        &cassie,
        &session,
        &[
            "ALTER TABLE by_old DROP CONSTRAINT by_old_id_primary_key",
            "ALTER TABLE by_new DROP CONSTRAINT by_new_pkey",
            "INSERT INTO by_old VALUES (1), (1)",
            "INSERT INTO by_new VALUES (1), (1)",
        ],
    );

    // Assert
    assert_eq!(dropped, [OK; 4]);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2438, #2376 and #2358.
#[test]
fn should_keep_constraint_names_as_well_as_rules_after_a_restart() {
    // Arrange
    let path = data_dir("constraint-names-kept");
    {
        let (cassie, session) = open(&path);
        let made = outcomes(
            &cassie,
            &session,
            &[
                "CREATE TABLE dp (id INT PRIMARY KEY, v INT)",
                "ALTER TABLE dp RENAME COLUMN id TO k",
                "ALTER TABLE dp RENAME TO moved_key",
                "CREATE TABLE u (a INT UNIQUE, b INT)",
                "ALTER TABLE u RENAME COLUMN a TO z",
                "ALTER TABLE u RENAME TO moved",
                "CREATE TABLE d (a INT, b INT)",
                "ALTER TABLE d ADD CONSTRAINT zz UNIQUE (a)",
            ],
        );
        assert_eq!(made, [OK; 8]);
        // Refused by PostgreSQL; the first rule has to hold either way.
        outcomes(
            &cassie,
            &session,
            &["ALTER TABLE d ADD CONSTRAINT zz UNIQUE (b)"],
        );
    }

    // Act
    let (cassie, session) = open(&path);
    let after = outcomes(
        &cassie,
        &session,
        &[
            "INSERT INTO d VALUES (1, 1), (1, 2)",
            "ALTER TABLE moved_key DROP CONSTRAINT dp_pkey",
            "ALTER TABLE moved DROP CONSTRAINT u_a_key",
            "INSERT INTO moved_key VALUES (1, 1), (1, 2)",
            "INSERT INTO moved VALUES (1, 1), (1, 2)",
        ],
    );

    // Assert
    assert_eq!(after, ["23505", OK, OK, OK, OK]);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2371.
#[test]
fn should_keep_casts_in_rules_as_well_as_defaults_after_a_restart() {
    // Arrange
    let path = data_dir("cast-rules-kept");
    {
        let (cassie, session) = open(&path);
        let made = outcomes(
            &cassie,
            &session,
            &[
                "CREATE TABLE c1 (n INT, CHECK (n > 2.5::int))",
                "CREATE TABLE c2 (s TEXT, CHECK (s::int > 5))",
                "CREATE TABLE c4 (id INT, g TEXT DEFAULT 1::text || 'x')",
            ],
        );
        assert_eq!(made, [OK; 3]);
    }

    // Act
    let (cassie, session) = open(&path);
    let after = outcomes(
        &cassie,
        &session,
        &[
            "INSERT INTO c1 VALUES (3)",
            "INSERT INTO c2 VALUES ('4')",
            "INSERT INTO c2 VALUES ('10')",
            "INSERT INTO c4 (id) VALUES (1)",
        ],
    );
    let filled = outcomes(
        &cassie,
        &session,
        &["ALTER TABLE c4 ADD CONSTRAINT g_is_1x CHECK (g = '1x')"],
    );

    // Assert
    assert_eq!(after, ["23514", "23514", OK, OK]);
    assert_eq!(filled, [OK]);
    let _ = std::fs::remove_dir_all(path);
}

/// Whether a replayed event that writes `payload` to `table` is applied.
fn replays(cassie: &Cassie, table: &str, id: &str, payload: serde_json::Value) -> bool {
    let batch = ProjectionReplayBatch {
        projection: canonical_test_collection(cassie, table),
        source_identity: "constraint-stream".to_owned(),
        batch_id: format!("batch-{id}"),
        lag: 0,
        events: vec![ProjectionReplayEvent {
            event_id: format!("event-{id}"),
            checkpoint: format!("checkpoint-{id}"),
            position: None,
            document_id: id.to_owned(),
            payload: Some(payload),
        }],
    };
    cassie.replay_projection_batch(batch).is_ok()
}

/// Refs #2371.
#[test]
fn should_check_replayed_events_against_cast_rules() {
    // Arrange
    let path = data_dir("replayed-cast-rules");
    let (cassie, session) = open(&path);
    let made = outcomes(
        &cassie,
        &session,
        &["CREATE TABLE r (s TEXT, CHECK (s::int > 5))"],
    );
    assert_eq!(made, [OK]);

    // Act
    let applied = [
        ("row-1", serde_json::json!({"s": "4"})),
        ("row-2", serde_json::json!({"s": "10"})),
    ]
    .map(|(id, payload)| replays(&cassie, "r", id, payload));

    // Assert
    assert_eq!(applied, [false, true]);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2516.
#[test]
fn should_check_replayed_events_against_expression_as_well_as_cast_rules() {
    // Arrange
    let path = data_dir("replayed-check-rules");
    let (cassie, session) = open(&path);
    let made = outcomes(
        &cassie,
        &session,
        &["CREATE TABLE r (a INT, b INT, s TEXT, CHECK (a < b), CHECK (s::int > 5))"],
    );
    assert_eq!(made, [OK]);

    // Act
    let applied = [
        ("row-1", serde_json::json!({"a": 2, "b": 1, "s": "10"})),
        ("row-2", serde_json::json!({"a": 1, "b": 2, "s": "4"})),
        ("row-3", serde_json::json!({"a": 1, "b": 2, "s": "10"})),
    ]
    .map(|(id, payload)| replays(&cassie, "r", id, payload));

    // Assert
    assert_eq!(applied, [false, false, true]);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2615.
#[test]
fn should_keep_the_default_as_written_after_a_restart() {
    // Arrange
    let path = data_dir("written-default-kept");
    {
        let (cassie, session) = open(&path);
        let made = outcomes(
            &cassie,
            &session,
            &[
                "CREATE TABLE d1 (id INT PRIMARY KEY, c NUMERIC DEFAULT 3.14159)",
                "ALTER TABLE d1 ALTER COLUMN c TYPE INT",
                "ALTER TABLE d1 ALTER COLUMN c TYPE TEXT",
            ],
        );
        assert_eq!(made, [OK; 3]);
    }

    // Act
    let (cassie, session) = open(&path);
    let filled = cassie
        .execute_sql(
            &session,
            "INSERT INTO d1 (id) VALUES (1) RETURNING c",
            vec![],
        )
        .expect("insert with the default")
        .rows()
        .to_vec();

    // Assert
    assert_eq!(
        filled,
        [[cassie::types::Value::String("3.14159".to_owned())]]
    );
    let _ = std::fs::remove_dir_all(path);
}
