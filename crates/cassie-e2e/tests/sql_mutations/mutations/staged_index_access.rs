//! Statements find rows by index, whether or not their transaction has already
//! changed the table.

use cassie::app::CassieSession;
use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture, SqlFixture};

const ROWS: i64 = 600;
const COLUMNS: &str = "n, owner, label, token, part, day, seen, ratio, gone";
const KEYED: &str = "keyed_items";
const PLAIN: &str = "plain_items";

/// More index entries and rows than any of these statements needs, and far
/// fewer than the table has.
const FEW_ENTRIES: u64 = 120;

fn run(fixture: &SqlFixture, sql: &str) -> (String, Vec<Vec<Value>>) {
    run_as(fixture, &fixture.session, sql)
}

fn run_as(fixture: &SqlFixture, session: &CassieSession, sql: &str) -> (String, Vec<Vec<Value>>) {
    let result = fixture
        .cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"));
    (result.command().to_string(), result.rows().to_vec())
}

fn entries_read(fixture: &SqlFixture) -> u64 {
    fixture.cassie.midge.query_scan_entries_for_diagnostics()
}

fn item(n: i64) -> String {
    let label = if n % 7 == 0 {
        "NULL".to_owned()
    } else {
        format!("'Label-{}'", n % 200)
    };
    let gone = if n % 3 == 0 {
        "'2024-05-05 05:05:05'"
    } else {
        "NULL"
    };
    format!(
        "({n}, {owner}, {label}, '00000000-0000-0000-0000-{n:012}', {part}, \
         DATE '2024-01-01' + {n}, TIMESTAMP '2024-01-01 00:00:00' + INTERVAL '{n} hours', \
         {ratio}, {gone})",
        owner = n % 50,
        part = n % 150,
        ratio = (n % 5) - 2,
    )
}

/// One table with an index for every predicate, and the same rows without any.
fn fixture(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    for table in [KEYED, PLAIN] {
        run(
            &fixture,
            &format!(
                "CREATE TABLE {table} (n INT NOT NULL, owner INT NOT NULL, label TEXT, token UUID, \
                 part INT, day DATE, seen TIMESTAMP, ratio FLOAT, gone TIMESTAMP)"
            ),
        );
    }
    for (name, keys) in [
        ("n", "(n)"),
        ("owner", "(owner, n)"),
        ("label", "(label)"),
        ("lower", "(lower(label))"),
        ("token", "(token)"),
        ("day", "(day)"),
        ("seen", "(seen)"),
        ("ratio", "(ratio)"),
        ("live", "(part) WHERE gone IS NULL"),
    ] {
        run(
            &fixture,
            &format!("CREATE INDEX keyed_{name} ON {KEYED} {keys}"),
        );
    }
    for table in [KEYED, PLAIN] {
        for chunk in (1..=ROWS).collect::<Vec<_>>().chunks(100) {
            let items = chunk
                .iter()
                .map(|n| item(*n))
                .collect::<Vec<_>>()
                .join(", ");
            run(&fixture, &format!("INSERT INTO {table} VALUES {items}"));
        }
    }
    fixture
}

/// Changes that add keys, move rows between keys and remove rows.
fn stage_changes(fixture: &SqlFixture, table: &str) {
    for sql in [
        format!(
            "INSERT INTO {table} VALUES {}, {}, {}",
            item(601),
            item(602),
            item(620)
        ),
        format!(
            "UPDATE {table} SET owner = 3, label = 'Label-20', part = 12, day = '2024-01-08', \
             seen = '2024-01-01 07:00:00', ratio = -0.0, gone = NULL WHERE n = 300"
        ),
        format!("UPDATE {table} SET n = 700, token = NULL, label = NULL WHERE n = 53"),
        format!("DELETE FROM {table} WHERE n = 103"),
        format!("DELETE FROM {table} WHERE n = 602"),
    ] {
        run(fixture, &sql);
    }
}

/// Predicates that one index covers, for few rows each.
const COVERED: &[&str] = &[
    "n = 7",
    "n = 300",
    "n = 601",
    "n = 602",
    "n = 103",
    "n = 53",
    "n >= 598",
    "n BETWEEN 299 AND 301",
    "owner = 3",
    "owner = 3 AND n = 300",
    "owner = 3 AND n > 200",
    "label = 'Label-20'",
    "lower(label) = 'label-20'",
    "token = '00000000-0000-0000-0000-000000000300'",
    "token = '00000000-0000-0000-0000-000000000053'",
    "token = '00000000-0000-0000-0000-000000000620'",
    "day = '2024-01-08'",
    "day >= '2025-08-20'",
    "seen = '2024-01-01 07:00:00'",
    "seen >= '2024-01-25 20:00:00'",
];

/// Predicates that indexes cover in part, or one alternative at a time.
const PARTLY_COVERED: &[&str] = &[
    "n = 300 AND label = 'Label-20'",
    "n = 300 AND label = 'Label-1'",
    "n = 700 AND label IS NULL",
    "owner = 3 AND gone IS NULL",
    "owner = 3 AND n <> 300 AND gone IS NULL",
    "part = 12 AND gone IS NULL",
    "part = 12 AND gone IS NULL AND label LIKE 'Label%'",
    "n IN (7, 601, 700, 9999, NULL)",
    "lower(label) IN ('label-20', 'label-21')",
    "n = 7 OR n = 8 OR label = 'Label-20'",
    "(n IN (7, 8) OR (label = 'Label-20' AND part < 100) OR n = 9) AND n <> 8",
    "owner = 3 AND n IN (3, 300, 301)",
    "(owner = 3 AND n > 500) OR token = '00000000-0000-0000-0000-000000000620'",
    "label = 'Label-20' AND part = 12",
    "n > 298 AND n < 302 AND day > '2024-01-02'",
];

#[test]
fn should_read_by_index_after_staging_changes() {
    // Arrange
    let fixture = fixture("staged_index_reads");
    run(&fixture, "BEGIN");
    stage_changes(&fixture, KEYED);
    stage_changes(&fixture, PLAIN);

    for predicate in COVERED {
        // Act
        let read = |table: &str| {
            let sql = format!("SELECT {COLUMNS} FROM {table} WHERE {predicate}");
            let mut rows = run(&fixture, &sql).1;
            rows.sort_by_key(|row| format!("{row:?}"));
            rows
        };
        let expected = read(PLAIN);
        let before = entries_read(&fixture);
        let actual = read(KEYED);
        let entries = entries_read(&fixture) - before;

        // Assert
        assert_eq!(actual, expected, "{predicate}");
        assert!(
            entries <= FEW_ENTRIES,
            "{predicate}: read {entries} entries"
        );
    }
}

#[test]
fn should_read_the_first_rows_in_index_order_after_staging_changes() {
    // Arrange
    let fixture = fixture("staged_index_order");
    run(&fixture, "BEGIN");
    stage_changes(&fixture, KEYED);
    stage_changes(&fixture, PLAIN);

    for (columns, tail) in [
        ("n, label", "ORDER BY n LIMIT 5"),
        ("n, label", "ORDER BY n DESC LIMIT 5"),
        ("n", "WHERE n > 598 ORDER BY n LIMIT 3"),
        ("n, part", "WHERE owner = 3 ORDER BY n DESC LIMIT 4"),
        (
            "n, part",
            "WHERE owner = 3 AND n < 400 ORDER BY n DESC LIMIT 2",
        ),
        ("day, n", "WHERE day >= '2025-08-20' ORDER BY day LIMIT 3"),
    ] {
        // Act
        let expected = run(&fixture, &format!("SELECT {columns} FROM {PLAIN} {tail}"));
        let before = entries_read(&fixture);
        let actual = run(&fixture, &format!("SELECT {columns} FROM {KEYED} {tail}"));
        let entries = entries_read(&fixture) - before;

        // Assert
        assert_eq!(actual, expected, "{tail}");
        assert!(entries <= FEW_ENTRIES, "{tail}: read {entries} entries");
    }
}

fn update(table: &str, predicate: &str) -> String {
    format!(
        "UPDATE {table} SET label = 'changed', part = 1, owner = owner + 1 \
         WHERE {predicate} RETURNING n, owner, label"
    )
}

fn delete(table: &str, predicate: &str) -> String {
    format!("DELETE FROM {table} WHERE {predicate} RETURNING n, owner, label")
}

#[test]
fn should_write_by_index_after_staging_changes() {
    // Arrange
    let fixture = fixture("staged_index_writes");
    for predicate in COVERED.iter().chain(PARTLY_COVERED) {
        for statement in [update, delete] {
            run(&fixture, "BEGIN");
            stage_changes(&fixture, KEYED);
            stage_changes(&fixture, PLAIN);

            // Act
            let expected = run(&fixture, &statement(PLAIN, predicate));
            let before = entries_read(&fixture);
            let sql = statement(KEYED, predicate);
            let actual = run(&fixture, &sql);
            let entries = entries_read(&fixture) - before;
            let contents = [KEYED, PLAIN].map(|table| {
                let rows = format!("SELECT {COLUMNS} FROM {table} ORDER BY n, day");
                run(&fixture, &rows).1
            });
            run(&fixture, "ROLLBACK");

            // Assert
            assert_eq!(actual, expected, "{sql}");
            assert!(entries <= FEW_ENTRIES, "{sql}: read {entries} entries");
            assert_eq!(contents[0], contents[1], "{sql}");
        }
    }
}

#[test]
fn should_write_by_every_kind_of_key_outside_a_transaction() {
    // Arrange
    let fixture = fixture("index_writes");

    for predicate in COVERED.iter().chain(PARTLY_COVERED) {
        // Act
        let change = |table: &str| {
            format!("UPDATE {table} SET gone = NULL WHERE {predicate} RETURNING n, label")
        };
        let expected = run(&fixture, &change(PLAIN));
        let before = entries_read(&fixture);
        let actual = run(&fixture, &change(KEYED));
        let entries = entries_read(&fixture) - before;

        // Assert
        assert_eq!(actual, expected, "{predicate}");
        assert!(
            entries <= FEW_ENTRIES,
            "{predicate}: read {entries} entries"
        );
    }
}

#[test]
fn should_find_zero_with_either_sign_by_index() {
    // Arrange
    let fixture = sql_fixture("staged_signed_zero", &[]);
    for table in ["keyed_zero", "plain_zero"] {
        run(
            &fixture,
            &format!("CREATE TABLE {table} (n INT, ratio FLOAT NOT NULL, part INT NOT NULL)"),
        );
    }
    run(
        &fixture,
        "CREATE INDEX keyed_zero_ratio ON keyed_zero (ratio, part)",
    );
    for table in ["keyed_zero", "plain_zero"] {
        run(
            &fixture,
            &format!(
                "INSERT INTO {table} VALUES (1, 0.0, 1), (2, -0.0, 1), (3, 0.5, 1), (4, -0.5, 1), \
                 (5, 0.0, 2), (6, -0.0, 2)"
            ),
        );
    }

    for predicate in [
        "ratio = 0",
        "ratio = -0.0 AND part = 2",
        "ratio >= 0",
        "ratio > 0",
        "ratio < 0",
        "ratio <= 0",
        "ratio BETWEEN 0 AND 0",
    ] {
        run(&fixture, "BEGIN");
        for table in ["keyed_zero", "plain_zero"] {
            run(
                &fixture,
                &format!("INSERT INTO {table} VALUES (7, -0.0, 2), (8, 0.0, 2)"),
            );
        }

        // Act
        let change = |table: &str| format!("DELETE FROM {table} WHERE {predicate} RETURNING n");
        let expected = run(&fixture, &change("plain_zero"));
        let scans = full_scans(&fixture);
        let actual = run(&fixture, &change("keyed_zero"));
        let scanned = full_scans(&fixture) - scans;
        run(&fixture, "ROLLBACK");

        // Assert
        assert_eq!(actual, expected, "{predicate}");
        assert_eq!(scanned, 0, "{predicate}");
    }
}

fn full_scans(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["read_paths"]["dml_full_scan_total"]
        .as_u64()
        .unwrap_or_default()
}

#[test]
fn should_scan_the_table_when_a_filter_accepts_most_of_it() {
    // Arrange
    let fixture = fixture("unselective_index");
    let before = full_scans(&fixture);

    // Act
    let updated = run(
        &fixture,
        &format!("UPDATE {KEYED} SET gone = NULL WHERE n > 5"),
    );
    let scans = full_scans(&fixture) - before;

    // Assert
    assert_eq!(updated.0, "UPDATE 595");
    assert_eq!(scans, 1);
}

#[test]
fn should_prefer_the_index_that_names_fewer_rows() {
    // Arrange
    let fixture = sql_fixture("smallest_index_first", &[]);
    run(
        &fixture,
        "CREATE TABLE tickets (id INT, status TEXT, body TEXT, asked INT)",
    );
    run(&fixture, "CREATE INDEX a_status ON tickets (status)");
    run(&fixture, "CREATE INDEX b_asked ON tickets (asked)");
    for start in (0..3_000).step_by(1_000) {
        let rows = (start..start + 1_000)
            .map(|id| format!("({id}, '{}', 'b', {})", ["open", "done"][id % 2], id / 4))
            .collect::<Vec<_>>()
            .join(", ");
        run(&fixture, &format!("INSERT INTO tickets VALUES {rows}"));
    }
    let before = entries_read(&fixture);

    // Act
    let updated = run(
        &fixture,
        "UPDATE tickets SET body = 'x' WHERE status = 'open' AND asked = 77 RETURNING id",
    );
    let entries = entries_read(&fixture) - before;

    // Assert
    assert_eq!(
        updated.1,
        vec![vec![Value::Int64(308)], vec![Value::Int64(310)]]
    );
    assert!(entries <= FEW_ENTRIES, "read {entries} entries");
}

#[test]
fn should_see_rows_of_other_sessions_by_index_as_the_isolation_level_allows() {
    for (isolation, visible) in [("READ COMMITTED", true), ("REPEATABLE READ", false)] {
        // Arrange
        let fixture = fixture("staged_index_isolation");
        let other = fixture.cassie.create_session("root", None);
        run(&fixture, &format!("BEGIN ISOLATION LEVEL {isolation}"));
        stage_changes(&fixture, KEYED);
        run_as(
            &fixture,
            &other,
            &format!("INSERT INTO {KEYED} VALUES {}", item(650)),
        );
        run_as(
            &fixture,
            &other,
            &format!("UPDATE {KEYED} SET owner = 49 WHERE n = 8"),
        );

        // Act
        let inserted = run(
            &fixture,
            &format!("SELECT owner FROM {KEYED} WHERE n = 650"),
        );
        let moved = run(
            &fixture,
            &format!("SELECT n FROM {KEYED} WHERE owner = 49 AND n < 40"),
        );
        let staged = run(
            &fixture,
            &format!("SELECT owner FROM {KEYED} WHERE n = 300"),
        );
        run(&fixture, "ROLLBACK");

        // Assert
        let rows = |value: i64| {
            if visible {
                vec![vec![Value::Int64(value)]]
            } else {
                Vec::new()
            }
        };
        assert_eq!(inserted.1, rows(0), "{isolation}");
        assert_eq!(moved.1, rows(8), "{isolation}");
        assert_eq!(staged.1, vec![vec![Value::Int64(3)]], "{isolation}");
    }
}

#[test]
fn should_read_by_index_from_a_table_created_in_the_same_transaction() {
    // Arrange
    let fixture = sql_fixture("staged_index_new_table", &[]);
    run(&fixture, "BEGIN");
    run(
        &fixture,
        "CREATE TABLE fresh (id INT PRIMARY KEY, code TEXT, grp INT)",
    );
    run(
        &fixture,
        "INSERT INTO fresh SELECT g, 'c' || g, g % 4 FROM generate_series(1, 300) g",
    );
    run(&fixture, "CREATE INDEX fresh_code ON fresh (code)");

    // Act
    let by_key = run(&fixture, "SELECT code FROM fresh WHERE id = 299");
    let by_code = run(&fixture, "SELECT id FROM fresh WHERE code = 'c77'");
    let updated = run(
        &fixture,
        "UPDATE fresh SET code = 'moved' WHERE id = 77 RETURNING id",
    );
    let moved = run(
        &fixture,
        "SELECT id FROM fresh WHERE code = 'moved' OR code = 'c77'",
    );
    run(&fixture, "COMMIT");
    let committed = run(&fixture, "SELECT id FROM fresh WHERE code = 'moved'");

    // Assert
    assert_eq!(by_key.1, vec![vec![Value::String("c299".into())]]);
    for (rows, step) in [
        (by_code, "by code"),
        (updated, "update"),
        (moved, "moved"),
        (committed, "committed"),
    ] {
        assert_eq!(rows.1, vec![vec![Value::Int64(77)]], "{step}");
    }
}

/// A small generator, so that a failing run can be repeated.
struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: i64) -> i64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        i64::try_from((self.0 >> 33) % u64::try_from(sides).unwrap()).unwrap()
    }

    fn comparison(&mut self) -> String {
        let n = self.below(ROWS + 20);
        match self.below(9) {
            0 => format!("n = {n}"),
            1 => format!("owner = {}", n % 50),
            2 => format!("label = 'Label-{}'", n % 200),
            3 => format!("lower(label) = 'label-{}'", n % 200),
            4 => format!("part = {} AND gone IS NULL", n % 150),
            5 => format!("day = '2024-{:02}-{:02}'", 1 + n % 12, 1 + n % 28),
            6 => format!("n BETWEEN {n} AND {}", n + self.below(12)),
            7 => format!("n IN ({n}, {}, {})", self.below(ROWS), self.below(ROWS)),
            _ => format!("seen >= '2024-01-2{}'", self.below(8)),
        }
    }

    fn predicate(&mut self) -> String {
        let first = self.comparison();
        match self.below(6) {
            0 => format!("{first} AND gone IS NULL"),
            1 => format!("{first} AND {}", self.comparison()),
            2 => format!("({first} OR {})", self.comparison()),
            3 => format!(
                "({first} OR {}) AND {}",
                self.comparison(),
                self.comparison()
            ),
            4 => format!("{first} AND ratio > {}", self.below(4) - 2),
            _ => first,
        }
    }

    fn change(&mut self) -> String {
        let n = self.below(ROWS);
        match self.below(5) {
            0 => format!("owner = {}", n % 50),
            1 => format!("label = 'Label-{}'", n % 200),
            2 => format!("part = {}, gone = NULL", n % 150),
            3 => format!("label = NULL, day = DATE '2024-01-01' + {n}"),
            _ => format!("n = n + {}, gone = '2024-02-02'", self.below(3)),
        }
    }

    /// A statement over `{table}`.
    fn statement(&mut self) -> String {
        match self.below(10) {
            0 => format!("INSERT INTO {{table}} VALUES {}", item(self.below(ROWS + 50))),
            1 | 2 => format!("DELETE FROM {{table}} WHERE {} RETURNING n, owner", self.predicate()),
            3..=5 => {
                let change = self.change();
                format!(
                    "UPDATE {{table}} SET {change} WHERE {} RETURNING n, owner, label",
                    self.predicate()
                )
            }
            _ => format!(
                "SELECT n, owner, label, part, day, gone FROM {{table}} WHERE {} ORDER BY n, day, owner, label",
                self.predicate()
            ),
        }
    }
}

#[test]
fn should_agree_with_a_table_without_indexes_over_random_transactions() {
    // Arrange
    let fixture = fixture("staged_index_random");
    let mut dice = Dice(20_261_222);

    for _ in 0..6 {
        run(&fixture, "BEGIN");
        for step in 0..60 {
            if step == 30 {
                run(&fixture, "SAVEPOINT midway");
            }
            if step == 45 && dice.below(2) == 0 {
                run(&fixture, "ROLLBACK TO SAVEPOINT midway");
            }
            let statement = dice.statement();

            // Act
            let [keyed, plain] =
                [KEYED, PLAIN].map(|table| run(&fixture, &statement.replace("{table}", table)));

            // Assert
            assert_eq!(keyed, plain, "{statement}");
        }
        run(
            &fixture,
            ["COMMIT", "ROLLBACK"][usize::from(dice.below(3) == 0)],
        );
        let contents = [KEYED, PLAIN].map(|table| {
            run(
                &fixture,
                &format!("SELECT {COLUMNS} FROM {table} ORDER BY n, day, owner, label, part"),
            )
            .1
        });
        assert_eq!(contents[0], contents[1]);
    }
}
