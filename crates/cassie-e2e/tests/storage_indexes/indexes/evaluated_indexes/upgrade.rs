//! Indexes that an earlier release built from untyped values.

use super::entry_prefix;
use cassie::app::{Cassie, CassieSession, ProjectionReplayBatch, ProjectionReplayEvent};
use cassie::config::CassieRuntimeConfig;
use cassie::sql::ast::{BinaryOp, CastIdentity, CopyFormat, CopyStatement, Expr, FunctionCall};
use cassie::types::extended::ExtendedType;
use cassie::types::{DataType, Value};
use cassie_storage::adapter::{Midge, StorageFamily};
use cassie_test_support::support_sql::{canonical_test_collection, test_root_password};
use cassie_test_support::support_temp_dirs::IsolatedDataDir;
use serde_json::{json, Value as Json};

const DUPLICATE: &str = "23505";
/// The refusal of a write to a table whose unique index has no usable keys.
const NOT_REBUILT: &str = "55000";

/// A database directory that outlives the servers that open it.
pub(super) struct Database(IsolatedDataDir);

pub(super) struct Server {
    session: CassieSession,
    cassie: Cassie,
}

impl Database {
    pub(super) fn new(label: &str) -> Self {
        Self(IsolatedDataDir::new(label))
    }

    pub(super) fn start(&self) -> Server {
        let mut config = CassieRuntimeConfig::default();
        test_root_password().clone_into(&mut config.password);
        let cassie =
            Cassie::new_local_with_data_dir_and_config(self.0.path(), config).expect("open");
        cassie.startup().expect("start");
        Server {
            session: cassie.create_session("tester", None),
            cassie,
        }
    }
}

impl Server {
    pub(super) fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    pub(super) fn ids(&self, sql: &str) -> Vec<i64> {
        self.rows(sql)
            .iter()
            .map(|row| match row[0] {
                Value::Int64(id) => id,
                ref other => panic!("{sql} returned {other:?} for an id"),
            })
            .collect()
    }

    /// `"ok"`, or the SQLSTATE that `sql` fails with.
    pub(super) fn outcome(&self, sql: &str) -> &'static str {
        match self.cassie.execute_sql(&self.session, sql, vec![]) {
            Ok(_) => "ok",
            Err(error) => error.sql_state(),
        }
    }

    /// Replays one event into `table`, which stores `row` as the document `id`
    /// or deletes that document. Returns the SQLSTATE of a failure.
    fn replay(&self, table: &str, id: &str, row: Option<Json>) -> Result<u64, &'static str> {
        let batch = ProjectionReplayBatch {
            projection: canonical_test_collection(&self.cassie, table),
            source_identity: "numbers".to_owned(),
            batch_id: format!("batch-{id}"),
            lag: 0,
            events: vec![ProjectionReplayEvent {
                event_id: format!("event-{id}"),
                checkpoint: format!("checkpoint-{id}"),
                position: None,
                document_id: id.to_owned(),
                payload: row,
            }],
        };
        self.cassie
            .replay_projection_batch(batch)
            .map(|report| report.applied_event_count)
            .map_err(|error| error.sql_state())
    }

    /// The checkpoint of the last event that was replayed into `table`.
    fn checkpoint(&self, table: &str) -> Option<String> {
        let table = canonical_test_collection(&self.cassie, table);
        let metadata = self.cassie.midge.projection_metadata(&table);
        metadata.expect("read the projection")?.source_checkpoint
    }

    /// Whether `pg_index` calls the index valid and ready.
    pub(super) fn is_valid(&self, index: &str) -> bool {
        let state = self.rows(&format!(
            "SELECT pi.indisvalid, pi.indisready FROM pg_catalog.pg_index pi \
             JOIN pg_catalog.pg_class pc ON pc.oid = pi.indexrelid_oid \
             WHERE pc.relname = '{index}'"
        ));
        assert_eq!(state.len(), 1, "{index}");
        assert_eq!(state[0][0], state[0][1], "{index}");
        state[0][0] == Value::Bool(true)
    }

    /// Leaves `index` of `table` as an earlier release stored it: a definition
    /// of that release, and no entry for any row, as its keys were NULL.
    fn make_old(&self, table: &str, index: &str, change: impl FnOnce(&mut Json)) {
        let prefix = entry_prefix(&self.cassie, table, index);
        self.make_definition_old(index, change);
        let entries = self.entries(table);
        for key in entries.iter().filter(|key| key.starts_with(&prefix)) {
            self.cassie
                .midge
                .raw_delete(StorageFamily::Data, key)
                .expect("remove an entry");
        }
    }

    /// The stored definition of `index` and its key.
    pub(super) fn definition(&self, index: &str) -> (Vec<u8>, Json) {
        self.cassie
            .midge
            .raw_scan_prefix(StorageFamily::Data, b"")
            .expect("scan the database")
            .into_iter()
            .find_map(|(key, value)| {
                let definition = serde_json::from_slice::<Json>(&value).ok()?;
                let name = definition.get("name")?.as_str()?;
                (name.rsplit('.').next() == Some(index) && definition.get("expressions").is_some())
                    .then_some((key, definition))
            })
            .expect("a stored index definition")
    }

    /// Changes the stored definition of `index` to one of an earlier release,
    /// which keeps the entries that it has.
    pub(super) fn make_definition_old(&self, index: &str, change: impl FnOnce(&mut Json)) {
        let (key, mut definition) = self.definition(index);
        definition["definition_semantics_version"] = json!(1);
        change(&mut definition);
        let definition = serde_json::to_vec(&definition).expect("encode the definition");
        self.cassie
            .midge
            .raw_put(StorageFamily::Data, &key, &definition)
            .expect("store the definition");
    }

    /// Leaves every stored row unreadable, so that a start which rebuilds an
    /// index from the rows cannot do so.
    pub(super) fn break_rows(&self) {
        let midge = &self.cassie.midge;
        let rows = midge
            .raw_scan_prefix(StorageFamily::Data, b"")
            .expect("scan the database")
            .into_iter()
            .filter(|(_, value)| value.starts_with(b"CRB1"))
            .collect::<Vec<_>>();
        assert_ne!(rows.len(), 0);
        for (key, _) in rows {
            midge
                .raw_put(StorageFamily::Data, &key, b"CRB1")
                .expect("break a row");
        }
    }

    /// The keys of all index entries of `table`.
    pub(super) fn entries(&self, table: &str) -> Vec<Vec<u8>> {
        let midge = &self.cassie.midge;
        let relation = midge
            .collection_metadata(table)
            .expect("read the table")
            .expect("a stored table")
            .storage_id;
        let prefix = Midge::scalar_index_collection_prefix_for_diagnostics(relation);
        midge
            .raw_scan_prefix(StorageFamily::Data, &prefix)
            .expect("scan the entries")
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.cassie.shutdown();
    }
}

fn copy_into(table: &str) -> CopyStatement {
    CopyStatement {
        table: table.to_owned(),
        columns: Vec::new(),
        format: CopyFormat::Csv,
        header: false,
    }
}

fn stored(expression: &Expr) -> Json {
    json!(serde_json::to_string(expression).expect("encode an expression"))
}

fn cast(expr: Expr, data_type: DataType) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

const TAGS: [&str; 2] = [
    "CREATE TABLE ae (id INTEGER PRIMARY KEY, tags TEXT[])",
    "CREATE INDEX ae_u ON ae ((tags[1]))",
];

#[test]
fn should_rebuild_an_index_of_an_earlier_release_at_startup() {
    // Arrange
    let database = Database::new("evaluated-index-rebuild");
    let old = database.start();
    for sql in TAGS {
        old.rows(sql);
    }
    old.rows("INSERT INTO ae VALUES (1, ARRAY['x','a']), (2, ARRAY['y','b'])");
    old.make_old("ae", "ae_u", |index| index["unique"] = json!(true));
    drop(old);

    // Act
    let server = database.start();
    let found = server.ids("SELECT id FROM ae WHERE tags[1] = 'x'");
    let duplicate = server.outcome("INSERT INTO ae VALUES (3, ARRAY['x','c'])");
    let distinct = server.outcome("INSERT INTO ae VALUES (4, ARRAY['z'])");
    let valid = server.is_valid("ae_u");
    drop(server);
    let again = database.start();

    // Assert
    assert_eq!(found, [1]);
    assert_eq!([duplicate, distinct], [DUPLICATE, "ok"]);
    assert!(valid);
    assert_eq!(again.ids("SELECT id FROM ae WHERE tags[1] = 'z'"), [4]);
    assert_eq!(
        again.outcome("INSERT INTO ae VALUES (5, ARRAY['z','c'])"),
        DUPLICATE
    );
}

#[test]
fn should_replace_the_wrong_keys_of_an_old_index() {
    // Arrange
    let database = Database::new("evaluated-index-wrong-keys");
    let old = database.start();
    old.rows("CREATE TABLE n (id INT, v INT)");
    old.rows("CREATE UNIQUE INDEX n_u ON n ((v + 1))");
    old.rows("INSERT INTO n VALUES (1, 5), (2, 7)");
    let entries = old.entries("n");
    old.make_definition_old("n_u", |index| {
        let expression = index["expressions"][0].as_str().expect("an expression");
        let next = expression.replace("\"IntegerLiteral\":1", "\"IntegerLiteral\":2");
        assert_ne!(next, expression);
        index["expressions"] = json!([next]);
    });
    drop(old);

    // Act
    let server = database.start();
    let rebuilt = server.entries("n");
    let found = server.ids("SELECT id FROM n WHERE v + 2 = 7");
    let free = server.outcome("INSERT INTO n VALUES (3, 4)");
    let duplicate = server.outcome("INSERT INTO n VALUES (4, 5)");

    // Assert
    assert_eq!(rebuilt.len(), entries.len());
    assert!(entries.iter().all(|key| !rebuilt.contains(key)));
    assert_eq!(found, [1]);
    assert_eq!([free, duplicate], ["ok", DUPLICATE]);
}

#[test]
fn should_refuse_new_rows_until_the_stored_duplicates_of_an_old_index_are_removed() {
    // Arrange
    let database = Database::new("evaluated-index-duplicates");
    let old = database.start();
    for sql in TAGS {
        old.rows(sql);
    }
    old.rows("INSERT INTO ae VALUES (1, ARRAY['x','a']), (2, ARRAY['x','b'])");
    old.make_old("ae", "ae_u", |index| index["unique"] = json!(true));
    drop(old);
    let select = "SELECT id FROM ae WHERE tags[1] = 'x' ORDER BY id";

    // Act
    let server = database.start();
    let valid_with_duplicates = server.is_valid("ae_u");
    let found = server.ids(select);
    let refused = [
        "INSERT INTO ae VALUES (3, ARRAY['x','c'])",
        "INSERT INTO ae VALUES (4, ARRAY['y'])",
        "UPDATE ae SET tags = ARRAY['z'] WHERE id = 2",
        "INSERT INTO ae VALUES (2, ARRAY['z']) ON CONFLICT (id) DO UPDATE SET tags = ARRAY['z']",
        "INSERT INTO ae VALUES (5, ARRAY['x']) ON CONFLICT ((tags[1])) DO NOTHING",
    ]
    .map(|sql| (sql, server.outcome(sql)));
    let copied = server
        .cassie
        .copy_from_csv_stdin(&server.session, &copy_into("ae"), b"6,\"{w}\"\n")
        .map_err(|error| error.sql_state());
    let too_early = server.outcome("REINDEX INDEX ae_u");
    let removed = server.outcome("DELETE FROM ae WHERE id = 1");
    let rebuilt = server.outcome("REINDEX INDEX ae_u");
    let valid_afterwards = server.is_valid("ae_u");
    let left = server.ids(select);
    let distinct = server.outcome("INSERT INTO ae VALUES (4, ARRAY['y'])");
    let duplicate = server.outcome("INSERT INTO ae VALUES (6, ARRAY['y','e'])");

    // Assert
    assert!(!valid_with_duplicates);
    assert_eq!(found, [1, 2]);
    for (sql, outcome) in refused {
        assert_eq!(outcome, NOT_REBUILT, "{sql}");
    }
    assert_eq!(copied, Err(NOT_REBUILT));
    assert_eq!([too_early, removed, rebuilt], [DUPLICATE, "ok", "ok"]);
    assert!(valid_afterwards);
    assert_eq!(left, [2]);
    assert_eq!([distinct, duplicate], ["ok", DUPLICATE]);
}

#[test]
fn should_accept_new_rows_again_without_an_old_index_that_cannot_be_rebuilt() {
    // Arrange
    let database = Database::new("evaluated-index-dropped");
    let old = database.start();
    for sql in TAGS {
        old.rows(sql);
    }
    old.rows("INSERT INTO ae VALUES (1, ARRAY['x','a']), (2, ARRAY['x','b'])");
    old.make_old("ae", "ae_u", |index| index["unique"] = json!(true));
    drop(old);

    // Act
    let server = database.start();
    let refused = server.outcome("INSERT INTO ae VALUES (3, ARRAY['x','c'])");
    let copied = server.outcome("CREATE TABLE ae_copy (LIKE ae INCLUDING INDEXES)");
    let dropped = server.outcome("DROP INDEX ae_u");
    let accepted = server.outcome("INSERT INTO ae VALUES (3, ARRAY['x','c'])");

    // Assert
    assert_eq!([refused, copied], [NOT_REBUILT, "ok"]);
    assert_eq!([dropped, accepted], ["ok", "ok"]);
    assert_eq!(
        server.outcome("INSERT INTO ae_copy VALUES (1, ARRAY['x'])"),
        "ok"
    );
    assert_eq!(
        server.outcome("INSERT INTO ae_copy VALUES (2, ARRAY['x'])"),
        DUPLICATE
    );
}

#[test]
fn should_remove_the_rows_or_the_column_of_an_old_index_that_cannot_be_rebuilt() {
    // Arrange
    let first = "INSERT INTO ae VALUES (3, ARRAY['x','c'])";
    let second = "INSERT INTO ae VALUES (4, ARRAY['x','d'])";
    let changes = [
        (
            "TRUNCATE ae",
            vec![
                (first, NOT_REBUILT),
                ("REINDEX INDEX ae_u", "ok"),
                (first, "ok"),
                (second, DUPLICATE),
            ],
            vec![3],
        ),
        (
            "DROP TABLE ae",
            vec![(TAGS[0], "ok"), (first, "ok"), (second, "ok")],
            vec![3, 4],
        ),
        (
            "ALTER TABLE ae DROP COLUMN tags",
            vec![
                ("INSERT INTO ae VALUES (3)", "ok"),
                ("INSERT INTO ae VALUES (4)", "ok"),
            ],
            vec![1, 2, 3, 4],
        ),
    ];

    for (change, statements, ids) in changes {
        let database = Database::new("evaluated-index-removed");
        let old = database.start();
        for sql in TAGS {
            old.rows(sql);
        }
        old.rows("INSERT INTO ae VALUES (1, ARRAY['x','a']), (2, ARRAY['x','b'])");
        old.make_old("ae", "ae_u", |index| index["unique"] = json!(true));
        drop(old);
        let server = database.start();

        // Act
        let altered = server.outcome(change);
        let outcomes = statements
            .iter()
            .map(|(sql, _)| (*sql, server.outcome(sql)))
            .collect::<Vec<_>>();
        drop(server);
        let left = database.start().ids("SELECT id FROM ae ORDER BY id");

        // Assert
        assert_eq!(altered, "ok", "{change}");
        assert_eq!(outcomes, statements, "{change}");
        assert_eq!(left, ids, "{change}");
    }
}

#[test]
fn should_refuse_a_replay_of_new_rows_until_an_old_index_is_rebuilt() {
    // Arrange
    let database = Database::new("evaluated-index-replay");
    let old = database.start();
    old.rows("CREATE TABLE n (id INT PRIMARY KEY, v INT)");
    old.rows("CREATE INDEX n_u ON n ((v + 1))");
    old.rows("INSERT INTO n VALUES (1, 5), (2, 5)");
    old.make_old("n", "n_u", |index| index["unique"] = json!(true));
    drop(old);
    let server = database.start();
    let Value::String(first) = server.rows("SELECT _id FROM n WHERE id = 1")[0][0].clone() else {
        panic!("a row id is a text");
    };
    let row = |id: i64, v: i64| Some(json!({ "id": id, "v": v }));

    // Act
    let refused = server.replay("n", "new", row(3, 7));
    let checkpoint = server.checkpoint("n");
    let stored = server.ids("SELECT id FROM n ORDER BY id");
    let deleted = server.replay("n", &first, None);
    let rebuilt = server.outcome("REINDEX INDEX n_u");
    let repeated = server.replay("n", "new", row(3, 7));
    let duplicate = server.replay("n", "again", row(4, 7));

    // Assert
    assert_eq!(refused, Err(NOT_REBUILT));
    assert_eq!(checkpoint, None);
    assert_eq!(stored, [1, 2]);
    assert_eq!(deleted, Ok(1));
    assert_eq!(rebuilt, "ok");
    assert_eq!(repeated, Ok(1));
    assert!(duplicate.is_err());
    assert_eq!(server.checkpoint("n").as_deref(), Some("checkpoint-new"));
    assert_eq!(server.ids("SELECT id FROM n ORDER BY id"), [2, 3]);
}

#[test]
fn should_keep_the_operators_of_a_new_column_type_after_a_restart() {
    // Arrange
    let database = Database::new("evaluated-index-new-type");
    let server = database.start();
    server.rows("CREATE TABLE n (id INT PRIMARY KEY, v INT)");
    server.rows("CREATE UNIQUE INDEX n_u ON n ((v + 1))");
    server.rows("INSERT INTO n VALUES (1, 5), (2, 6)");
    server.rows("ALTER TABLE n ALTER COLUMN v TYPE BIGINT USING v::BIGINT");
    drop(server);

    // Act
    let server = database.start();
    let valid = server.is_valid("n_u");
    let found = server.ids("SELECT id FROM n WHERE v + 1 = 7");
    let outcomes = [
        server.outcome("INSERT INTO n VALUES (3, 6)"),
        server.outcome("INSERT INTO n VALUES (3, 5000000000)"),
        server.outcome("INSERT INTO n VALUES (4, 5000000000)"),
    ];

    // Assert
    assert!(valid);
    assert_eq!(found, [2]);
    assert_eq!(outcomes, [DUPLICATE, "ok", DUPLICATE]);
}

#[test]
fn should_not_read_an_old_index_that_depends_on_the_time_zone() {
    // Arrange
    let database = Database::new("evaluated-index-old-zone");
    let old = database.start();
    old.rows("CREATE TABLE events (id INT PRIMARY KEY, n INT, occurred_at TIMESTAMPTZ)");
    old.rows("INSERT INTO events VALUES (1, 5, '2023-12-31T23:30:00Z')");
    old.rows("CREATE INDEX events_day ON events ((n + 1))");
    let day = cast(Expr::Column("occurred_at".to_owned()), DataType::Date);
    old.make_old("events", "events_day", |index| {
        index["expressions"] = json!([stored(&day)]);
    });
    drop(old);

    // Act
    let server = database.start();
    let valid = server.is_valid("events_day");
    server.rows("SET TIME ZONE 'Europe/Berlin'");
    let found = server.ids("SELECT id FROM events WHERE occurred_at::date = '2024-01-01'");
    let written = server.outcome("INSERT INTO events VALUES (2, 5, '2024-01-01T23:30:00Z')");
    let next_day = server.ids("SELECT id FROM events WHERE occurred_at::date = '2024-01-02'");
    let rebuilt = server.outcome("REINDEX INDEX events_day");
    let dropped = server.outcome("DROP INDEX events_day");

    // Assert
    assert!(!valid);
    assert_eq!(found, [1]);
    assert_eq!(written, "ok");
    assert_eq!(next_day, [2]);
    assert_eq!([rebuilt, dropped], ["42P17", "ok"]);
}

#[test]
fn should_keep_the_instant_that_the_condition_of_an_old_index_was_built_with() {
    // Arrange
    let database = Database::new("evaluated-index-old-constant");
    let old = database.start();
    old.rows("CREATE TABLE events (id INT PRIMARY KEY, n INT, occurred_at TIMESTAMPTZ)");
    old.rows("INSERT INTO events VALUES (1, 5, '2023-12-31T23:30:00Z')");
    old.rows("INSERT INTO events VALUES (2, 5, '2024-01-01T00:30:00Z')");
    old.rows("CREATE INDEX recent ON events (n) WHERE n > 0");
    let since = Expr::Binary {
        left: Box::new(Expr::Column("occurred_at".to_owned())),
        op: BinaryOp::Gte,
        right: Box::new(cast(
            Expr::StringLiteral("2024-01-01".to_owned()),
            DataType::Extended(ExtendedType::TimestampTz { precision: None }),
        )),
    };
    old.make_old("events", "recent", |index| {
        index["predicate"] = stored(&since);
        index["unique"] = json!(true);
    });
    drop(old);
    let recent = "SELECT id FROM events WHERE n = 5 AND occurred_at >= '2024-01-01' ORDER BY id";

    // Act
    let server = database.start();
    let valid = server.is_valid("recent");
    let in_utc = server.ids(recent);
    server.rows("SET TIME ZONE 'Europe/Berlin'");
    let in_berlin = server.ids(recent);
    let outside = server.outcome("INSERT INTO events VALUES (3, 5, '2023-12-31T23:45:00Z')");
    let duplicate = server.outcome("INSERT INTO events VALUES (4, 5, '2024-01-01T00:45:00Z')");

    // Assert
    assert!(valid);
    assert_eq!(in_utc, [2]);
    assert_eq!(in_berlin, [1, 2]);
    assert_eq!([outside, duplicate], ["ok", DUPLICATE]);
}

#[test]
fn should_follow_a_rename_that_an_earlier_release_missed() {
    // Arrange
    let database = Database::new("evaluated-index-old-rename");
    let old = database.start();
    old.rows("CREATE TABLE mc (id INT PRIMARY KEY, \"Mail\" TEXT, note TEXT)");
    old.rows("INSERT INTO mc VALUES (1, 'A@x', 'a'), (2, 'b@x', 'b')");
    old.rows("CREATE INDEX mc_mail ON mc ((lower(\"Mail\")))");
    old.rows("CREATE INDEX mc_note ON mc ((lower(note)))");
    old.rows("ALTER TABLE mc RENAME COLUMN \"Mail\" TO \"eMail\"");
    let lower = |column: &str| {
        stored(&Expr::Function(Box::new(FunctionCall {
            name: "lower".to_owned(),
            args: vec![Expr::Column(column.to_owned())],
            ..FunctionCall::default()
        })))
    };
    old.make_old("mc", "mc_mail", |index| {
        index["expressions"] = json!([lower("Mail")]);
        index["unique"] = json!(true);
    });
    old.make_old("mc", "mc_note", |index| {
        index["expressions"] = json!([lower("Gone")]);
    });
    drop(old);

    // Act
    let server = database.start();
    let valid = [server.is_valid("mc_mail"), server.is_valid("mc_note")];
    let found = server.ids("SELECT id FROM mc WHERE lower(\"eMail\") = 'a@x'");
    let duplicate = server.outcome("INSERT INTO mc VALUES (3, 'a@X', 'c')");
    let unknown = server.outcome("INSERT INTO mc VALUES (4, 'd@x', 'a')");
    let by_note = server.ids("SELECT id FROM mc WHERE lower(note) = 'a' ORDER BY id");

    // Assert
    assert_eq!(valid, [true, false]);
    assert_eq!(found, [1]);
    assert_eq!([duplicate, unknown], [DUPLICATE, "ok"]);
    assert_eq!(by_note, [1, 4]);
}

#[test]
fn should_rebuild_more_old_indexes_than_storage_takes_flushes_at_once() {
    // Arrange
    let database = Database::new("evaluated-index-many");
    let old = database.start();
    let tables = (1..=40).map(|n| format!("s{n}")).collect::<Vec<_>>();
    for table in &tables {
        old.rows(&format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, email TEXT)"
        ));
        old.rows(&format!(
            "INSERT INTO {table} SELECT g, 'User' || g || '@x' FROM generate_series(1, 100) AS s(g)"
        ));
        old.rows(&format!(
            "CREATE UNIQUE INDEX {table}_u ON {table} (lower(email))"
        ));
        old.make_definition_old(&format!("{table}_u"), |_| ());
    }
    drop(old);

    // Act
    let server = database.start();
    let outcomes = tables
        .iter()
        .map(|table| {
            [
                "INSERT INTO $ VALUES (101, 'new@x')",
                "INSERT INTO $ VALUES (102, 'USER7@x')",
            ]
            .map(|sql| server.outcome(&sql.replace('$', table)))
        })
        .collect::<Vec<_>>();
    let rebuilt_again = tables
        .iter()
        .map(|table| server.outcome(&format!("REINDEX INDEX {table}_u")))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(outcomes, vec![["ok", DUPLICATE]; tables.len()]);
    assert_eq!(rebuilt_again, vec!["ok"; tables.len()]);
}
