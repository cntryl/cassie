//! Hash repair that ends between a schema change and its commit.

use crate::app::{Cassie, CassieSession, ProjectionHashRepairOwner};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use std::sync::mpsc;
use std::time::Duration;

struct LocalDataDir(std::path::PathBuf);

impl LocalDataDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cassie-ddl-hashes-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for LocalDataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    cassie
        .execute_sql(session, sql, vec![])
        .map(|result| result.rows().to_vec())
        .map_err(|error| format!("{sql}: {error}"))
}

fn finish(repair: &mut ProjectionHashRepairOwner) -> Result<(), String> {
    for _ in 0..50 {
        if !repair.has_work() {
            return Ok(());
        }
        repair.advance().map_err(|error| error.to_string())?;
    }
    Err("hash repair did not end".to_owned())
}

/// A table of 300 rows whose hashes are not computed yet, and a neighbor.
struct Fixture {
    cassie: Cassie,
    session: CassieSession,
    repair: ProjectionHashRepairOwner,
    _path: LocalDataDir,
}

impl Fixture {
    fn new(setup: &[&str]) -> Result<Self, String> {
        let path = LocalDataDir::new();
        let cassie =
            Cassie::new_local_with_data_dir_and_config(&path.0, CassieRuntimeConfig::default())
                .map_err(|error| error.to_string())?;
        cassie.startup().map_err(|error| error.to_string())?;
        let session = cassie.create_session("owner", None);
        let repair = cassie
            .begin_deferred_projection_hash_repair()
            .ok_or("no repair owner")?;
        let mut fixture = Self {
            cassie,
            session,
            repair,
            _path: path,
        };
        for sql in [
            "CREATE TABLE t (id INT PRIMARY KEY, x INT)",
            "CREATE TABLE t2 (id INT PRIMARY KEY, x INT)",
        ]
        .iter()
        .chain(setup)
        {
            fixture.run(sql)?;
        }
        finish(&mut fixture.repair)?;
        for table in ["t", "t2"] {
            fixture.run(&format!(
                "INSERT INTO {table} SELECT g, g * 10 FROM generate_series(1, 300) AS s(g)"
            ))?;
        }
        Ok(fixture)
    }

    fn run(&self, sql: &str) -> Result<Vec<Vec<Value>>, String> {
        run(&self.cassie, &self.session, sql)
    }

    /// The hashes of `rows` rows are published and match the stored rows.
    fn check_hashes(&self, name: &str, rows: usize) -> Result<(), String> {
        let midge = &self.cassie.midge;
        let collection = midge.canonical_collection_name(name);
        let stored = midge
            .projection_metadata(&collection)
            .map_err(|error| error.to_string())?;
        let published = self
            .cassie
            .publication_catalog
            .get_projection_metadata(&collection);
        for (place, record) in [("stored", stored), ("published", published)] {
            let hashes = record.ok_or(format!("no {place} record"))?.hashes;
            let state = hashes.root.state.as_str();
            if state != "current" || usize::try_from(hashes.rows.row_count) != Ok(rows) {
                let counted = hashes.rows.row_count;
                return Err(format!("{place}: {state} with {counted} of {rows} rows"));
            }
        }
        let report = midge
            .verify_projection_integrity(&collection, true, true, true)
            .map_err(|error| error.to_string())?;
        if report.state.as_str() != "verified" {
            return Err(format!("{name}: {report:?}"));
        }
        Ok(())
    }
}

/// Schema changes, and the name that `t` has afterwards.
const CHANGES: &[(&str, Option<&str>)] = &[
    ("ALTER TABLE t RENAME TO w", Some("w")),
    ("ALTER TABLE t ADD COLUMN y INT", Some("t")),
    ("ALTER TABLE t ADD COLUMN y INT DEFAULT 7", Some("t")),
    ("ALTER TABLE t DROP COLUMN x", Some("t")),
    ("ALTER TABLE t RENAME COLUMN x TO z", Some("t")),
    ("ALTER TABLE t ALTER COLUMN x SET DEFAULT 5", Some("t")),
    ("ALTER TABLE t ALTER COLUMN x SET NOT NULL", Some("t")),
    ("ALTER TABLE t ALTER COLUMN x TYPE BIGINT", Some("t")),
    (
        "ALTER TABLE t ADD CONSTRAINT positive CHECK (x > 0)",
        Some("t"),
    ),
    ("ALTER TABLE t ADD CONSTRAINT single UNIQUE (x)", Some("t")),
    ("ALTER TABLE t DROP CONSTRAINT small", Some("t")),
    ("ALTER TABLE t SET SCHEMA s", Some("s.t")),
    ("ALTER SCHEMA s RENAME TO s2", Some("t")),
    ("CREATE INDEX t_x ON t (x)", Some("t")),
    ("DROP INDEX t_id_x", Some("t")),
    ("TRUNCATE t2", Some("t")),
    ("DROP TABLE t", None),
    (
        "CREATE TABLE u (id INT PRIMARY KEY REFERENCES t (id))",
        Some("t"),
    ),
    ("CREATE VIEW v AS SELECT x FROM t", Some("t")),
    ("CREATE TABLE u AS SELECT x FROM t", Some("t")),
    ("CREATE MATERIALIZED VIEW m AS SELECT x FROM t", Some("t")),
    ("COMMENT ON TABLE t IS 'rows'", Some("t")),
    (
        "ALTER TABLE t ADD COLUMN y INT; ALTER TABLE t RENAME TO w",
        Some("w"),
    ),
    (
        "ALTER TABLE t RENAME TO w; ALTER TABLE w RENAME TO t",
        Some("t"),
    ),
    (
        "ALTER TABLE t ADD COLUMN y INT; ALTER TABLE t2 ADD COLUMN y INT",
        Some("t"),
    ),
];

const SETUP: &[&str] = &[
    "CREATE SCHEMA s",
    "ALTER TABLE t ADD CONSTRAINT small CHECK (x < 1000000)",
    "CREATE INDEX t_id_x ON t (id, x)",
];

fn change_beside_repair(change: &str, name: Option<&str>) -> Result<(), String> {
    let mut fixture = Fixture::new(SETUP)?;
    fixture.run("BEGIN")?;
    for statement in change.split("; ") {
        fixture.run(statement)?;
    }
    finish(&mut fixture.repair)?;
    fixture.run("COMMIT")?;
    finish(&mut fixture.repair)?;
    if change != "TRUNCATE t2" {
        fixture.check_hashes("t2", 300)?;
    }
    let Some(name) = name else {
        return Ok(());
    };
    fixture.check_hashes(name, 300)?;
    fixture
        .run(&format!("INSERT INTO {name} (id) VALUES (301)"))
        .or_else(|error| {
            // The column that must not be null.
            if change.contains("NOT NULL") {
                fixture.run("INSERT INTO t VALUES (301, 1)")
            } else {
                Err(error)
            }
        })?;
    finish(&mut fixture.repair)?;
    fixture.check_hashes(name, 301)?;
    let rows = fixture.run(&format!("SELECT count(*), sum(id) FROM {name}"))?;
    if rows != [[Value::Int64(301), Value::Int64(301 * 302 / 2)]] {
        return Err(format!("rows {rows:?}"));
    }
    Ok(())
}

/// Refs #2794
#[test]
fn should_commit_autocommit_column_rename_when_hash_repair_ends_before_implicit_commit() {
    // Arrange
    let mut fixture = Fixture::new(SETUP).expect("local hash-repair fixture");
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let cassie = &fixture.cassie;
    let session = &fixture.session;
    let _hook =
        crate::app::query_lifecycle::authority_test_hooks::install_before_implicit_ddl_commit(
            cassie, session, entered_tx, resume_rx,
        );
    let repair = &mut fixture.repair;

    // Act
    std::thread::scope(|scope| {
        let helper = scope.spawn(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("autocommit DDL reached its implicit commit");
            let finished = finish(repair);
            resume_tx.send(()).expect("resume implicit DDL commit");
            finished.expect("finish table hash repair while DDL is staged");
        });
        run(cassie, session, "ALTER TABLE t RENAME COLUMN x TO z")
            .expect("autocommit column rename");
        helper.join().expect("hash-repair helper");
    });

    // Assert
    assert_eq!(fixture.session.transaction_status(), "idle");
    assert_eq!(
        fixture
            .run("SELECT z FROM t WHERE id = 1")
            .expect("read renamed column"),
        [[Value::Int64(10)]]
    );
    fixture
        .check_hashes("t", 300)
        .expect("renamed table retains complete hashes");
}

/// Refs #2794
#[test]
fn should_commit_schema_changes_when_hash_repair_ends_beside_them() {
    // Arrange
    let changes = CHANGES;

    // Act
    let failures = changes
        .iter()
        .filter_map(|(change, name)| {
            change_beside_repair(change, *name)
                .err()
                .map(|error| format!("{change} => {error}"))
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Refs #2794
#[test]
fn should_refuse_rewrites_when_another_session_wrote_before_the_repair() {
    // Arrange
    let changes = [
        "ALTER TABLE t RENAME TO w",
        "ALTER TABLE t ADD COLUMN y INT DEFAULT 7",
        "ALTER TABLE t DROP COLUMN x",
        "ALTER TABLE t RENAME COLUMN x TO z",
        "ALTER TABLE t ALTER COLUMN x SET NOT NULL",
        "ALTER TABLE t ALTER COLUMN x TYPE BIGINT",
        "ALTER TABLE t ADD CONSTRAINT positive CHECK (x > 0)",
        "ALTER TABLE t ADD CONSTRAINT single UNIQUE (x)",
        "CREATE INDEX t_x ON t (x)",
    ];
    let writes = [
        ("UPDATE t SET x = 20 WHERE id = 1", 300),
        ("INSERT INTO t VALUES (301, 20)", 301),
        ("DELETE FROM t WHERE id = 1", 299),
    ];
    let attempt = |change: &str, write: &str, rows: usize| -> Result<(), String> {
        let mut fixture = Fixture::new(&[])?;
        let other = fixture.cassie.create_session("other", None);
        fixture.run("BEGIN")?;
        fixture.run(change)?;
        run(&fixture.cassie, &other, write)?;
        finish(&mut fixture.repair)?;
        if fixture.run("COMMIT").is_ok() {
            return Err("committed".to_owned());
        }
        fixture.run("ROLLBACK").ok();
        finish(&mut fixture.repair)?;
        fixture.check_hashes("t", rows)
    };

    // Act
    let mut failures = Vec::new();
    for change in changes {
        for (write, rows) in writes {
            if let Err(error) = attempt(change, write, rows) {
                failures.push(format!("{change} beside {write} => {error}"));
            }
        }
    }

    // Assert
    assert!(failures.is_empty(), "{failures:#?}");
}
