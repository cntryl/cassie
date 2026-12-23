//! A SELECT whose filter an index covers in part reads only the rows that the
//! index names, and returns what a scan returns.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const ROWS: usize = 1_200;

fn table(fixture: &SqlFixture, name: &str) {
    fixture
        .execute(&format!(
            "CREATE TABLE {name} (id INTEGER NOT NULL, owner INTEGER NOT NULL, status TEXT, \
             price NUMERIC(10,2), placed TIMESTAMPTZ, note TEXT)"
        ))
        .unwrap();
    for rows in (0..ROWS).collect::<Vec<_>>().chunks(300) {
        let rows = rows
            .iter()
            .map(|id| {
                let status = ["'new'", "'paid'", "NULL"][id / 7 % 3];
                format!(
                    "({id}, {}, {status}, {}.25, '2024-01-01 00:00+00'::timestamptz + interval '{id} hours', 'note {}')",
                    id * 7 % 300,
                    id % 50,
                    id % 37
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        fixture
            .execute(&format!("INSERT INTO {name} VALUES {rows}"))
            .unwrap();
    }
}

/// `plain` and `keyed` with the same rows. Only `keyed` has indexes.
fn tables(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    table(&fixture, "plain");
    table(&fixture, "keyed");
    for (index, keys) in [
        ("keyed_owner", "(owner)"),
        ("keyed_placed", "(placed)"),
        ("keyed_note", "(lower(note))"),
        ("keyed_new", "(price) WHERE status = 'new'"),
    ] {
        fixture
            .execute(&format!("CREATE INDEX {index} ON keyed {keys}"))
            .unwrap();
    }
    fixture
}

struct Reads {
    scans: u64,
    named: u64,
    rows: u64,
}

fn reads(fixture: &SqlFixture) -> Reads {
    let metrics = fixture.cassie.metrics();
    let read = |name: &str| metrics["read_paths"][name].as_u64().unwrap();
    Reads {
        scans: read("collection_scans"),
        named: read("index_candidate_reads"),
        rows: read("index_candidate_rows"),
    }
}

/// The rows of `query` on `keyed`, which are those on `plain`, and what it read.
fn run(fixture: &SqlFixture, query: &str) -> (bool, Reads) {
    let before = reads(fixture);
    let keyed = fixture.rows(&query.replace("{t}", "keyed"));
    let after = reads(fixture);
    let plain = fixture.rows(&query.replace("{t}", "plain"));
    let read = Reads {
        scans: after.scans - before.scans,
        named: after.named - before.named,
        rows: after.rows - before.rows,
    };
    (!keyed.is_empty() && keyed == plain, read)
}

#[test]
fn should_read_only_the_rows_an_index_names() {
    // Arrange
    let fixture = tables("named_row_reads");
    let queries = [
        "SELECT id, status FROM {t} WHERE owner = 14 AND status IS NULL ORDER BY id",
        "SELECT id, upper(note) FROM {t} WHERE owner = 14 ORDER BY id",
        "SELECT count(*), sum(price), max(note) FROM {t} WHERE owner = 14 AND price > 1",
        "SELECT status, count(*) FROM {t} WHERE owner = 14 GROUP BY status ORDER BY status",
        "SELECT DISTINCT status FROM {t} WHERE owner = 14 ORDER BY status",
        "SELECT id, row_number() OVER (ORDER BY id) FROM {t} WHERE owner = 14 ORDER BY id",
        "SELECT * FROM {t} AS aliased WHERE aliased.owner = 14 AND note <> 'x' ORDER BY aliased.id",
        "SELECT id FROM {t} WHERE owner IN (14, 21) AND status = 'paid' ORDER BY id",
        "SELECT id FROM {t} WHERE (owner = 14 OR owner = 21) AND note LIKE '%1' ORDER BY id",
        "SELECT id, note FROM {t} WHERE placed < '2024-01-01 05:00+00'::timestamptz - interval '1 hour' \
         AND note IS NOT NULL ORDER BY id",
        "SELECT id, price FROM {t} WHERE lower(note) = lower('NOTE 3') AND id < 900 ORDER BY id",
        "SELECT id, note FROM {t} WHERE status = 'new' AND price = 12.25 AND id > 0 ORDER BY id",
        "SELECT (SELECT max(id) FROM {t} WHERE owner = 14 AND note <> 'x')",
        "SELECT EXISTS (SELECT 1 FROM {t} WHERE owner = 14 AND note <> 'x')",
        "WITH some AS (SELECT * FROM {t} WHERE owner = 14 AND note <> 'x') SELECT count(*) FROM some",
    ];

    // Act
    let results = queries.map(|query| (query, run(&fixture, query)));

    // Assert
    for (query, (same_rows, read)) in results {
        assert!(same_rows, "{query}");
        assert_eq!((read.scans, read.named), (0, 1), "{query}");
        assert!(read.rows <= 40, "{} rows for {query}", read.rows);
    }
}

#[test]
fn should_scan_when_an_index_names_most_rows() {
    // Arrange
    let fixture = tables("unselective_index");

    // Act
    let (same_rows, read) = run(
        &fixture,
        "SELECT DISTINCT status FROM {t} WHERE owner > 3 AND note <> 'x' ORDER BY status",
    );

    // Assert
    assert!(same_rows);
    assert_eq!((read.scans, read.named), (1, 0));
}

#[test]
fn should_not_evaluate_a_filter_for_rows_an_index_rules_out() {
    // Arrange
    let fixture = tables("ruled_out_rows");

    // Act
    let rows = fixture.rows("SELECT DISTINCT id FROM keyed WHERE owner = 7 AND 10 / id = 10");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
}

#[test]
fn should_score_named_rows_against_the_whole_table() {
    // Arrange
    let fixture = tables("named_row_scores");
    for name in ["plain", "keyed"] {
        fixture
            .execute(&format!(
                "CREATE INDEX {name}_words ON {name} USING fulltext (note)"
            ))
            .unwrap();
    }

    // Act
    let (same_rows, _) = run(
        &fixture,
        "SELECT id, search_score(note, 'note 3') FROM {t} \
         WHERE owner = 21 AND search(note, 'note') ORDER BY id",
    );

    // Assert
    assert!(same_rows);
}

#[test]
fn should_see_one_snapshot_through_an_index() {
    // Arrange
    let fixture = tables("named_row_snapshot");
    let reader = fixture.cassie.create_session("root", None);
    let read = |sql: &str| {
        let result = fixture.cassie.execute_sql(&reader, sql, Vec::new());
        result.unwrap().rows().to_vec()
    };
    let query = "SELECT DISTINCT id FROM keyed WHERE owner = 14 AND note <> 'x' ORDER BY id";
    read("BEGIN ISOLATION LEVEL REPEATABLE READ");
    let first = read(query);

    // Act
    fixture
        .execute("UPDATE keyed SET owner = 14 WHERE id = 0")
        .unwrap();
    fixture
        .execute("DELETE FROM keyed WHERE owner = 14 AND id > 0")
        .unwrap();
    let second = read(query);
    read("COMMIT");
    let third = read(query);

    // Assert
    assert_eq!(first.len(), 4);
    assert_eq!(second, first);
    assert_eq!(third, vec![vec![Value::Int64(0)]]);
}

#[test]
fn should_compare_domains_the_same_way_through_an_index() {
    // Arrange
    let fixture = sql_fixture(
        "indexed_domains",
        &[
            "CREATE DOMAIN quantity AS INTEGER CHECK (VALUE > -100)",
            "CREATE DOMAIN amount AS NUMERIC(10,2)",
            "CREATE DOMAIN day AS DATE",
            "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
            "CREATE TABLE plain (id INTEGER, q quantity, a amount, d day, m mood)",
            "CREATE TABLE keyed (id INTEGER, q quantity, a amount, d day, m mood)",
        ],
    );
    for table in ["plain", "keyed"] {
        fixture
            .execute(&format!(
                "INSERT INTO {table} VALUES (1, 7, 7.5, '2024-01-01', 'sad'), \
                 (2, 8, 12.51, '10000-01-01', 'ok'), (3, -7, -7.5, '0044-03-15 BC', 'happy'), \
                 (4, NULL, NULL, NULL, NULL), (5, 77, 77, '2023-12-31', 'ok')"
            ))
            .unwrap();
    }
    for column in ["q", "a", "d", "m"] {
        fixture
            .execute(&format!("CREATE INDEX keyed_{column} ON keyed ({column})"))
            .unwrap();
    }
    let constants = [
        ("q", "7"),
        ("q", "7.5"),
        ("q", "7.0::float8"),
        ("a", "7.5"),
        ("a", "7"),
        ("a", "12.505"),
        ("d", "'2024-01-01'"),
        ("d", "'2024-01-01 12:00'::timestamp"),
        ("d", "'2024-01-01'::date + 1"),
        ("m", "'ok'"),
        ("m", "'ok'::mood"),
    ];

    // Act
    let different = ["=", "<", "<=", ">", ">="]
        .iter()
        .flat_map(|op| constants.map(|(column, constant)| format!("{column} {op} {constant}")))
        .filter(|condition| {
            let rows = |table: &str| {
                fixture.rows(&format!(
                    "SELECT DISTINCT id FROM {table} WHERE {condition} ORDER BY id"
                ))
            };
            rows("plain") != rows("keyed")
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert!(reads(&fixture).named > 40);
}

#[test]
fn should_explain_which_indexes_can_name_the_rows() {
    // Arrange
    let fixture = tables("explained_row_names");
    let explain = |statement: &str| {
        let rows = fixture.rows(statement);
        let Value::String(plan) = &rows[0][0] else {
            panic!("a plan is text");
        };
        plan.split(' ')
            .filter(|part| part.starts_with("index_candidate"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    // Act
    let covered = explain(
        "EXPLAIN SELECT DISTINCT id FROM keyed \
         WHERE owner = 14 AND note <> 'x' AND placed > now() - interval '1 day'",
    );
    let uncovered = explain("EXPLAIN SELECT DISTINCT id FROM keyed WHERE note <> 'x'");
    let analyzed =
        explain("EXPLAIN ANALYZE SELECT DISTINCT id FROM keyed WHERE owner = 14 AND note <> 'x'");

    // Assert
    assert_eq!(covered, ["index_candidates=keyed_owner,keyed_placed"]);
    assert_eq!(uncovered, Vec::<String>::new());
    assert_eq!(
        analyzed,
        ["index_candidates=keyed_owner", "index_candidate_rows=4"]
    );
}
