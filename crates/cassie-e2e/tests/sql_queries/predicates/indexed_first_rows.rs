//! `ORDER BY key LIMIT n` with conditions that no index covers reads the first
//! rows along the index on the key, and returns what a sort of the table does.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const ROWS: usize = 1_200;

/// `plain` and `keyed` with the same rows. Only `keyed` has indexes.
fn tables(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    for table in ["plain", "keyed"] {
        fixture
            .execute(&format!(
                "CREATE TABLE {table} (id INTEGER NOT NULL, owner INTEGER NOT NULL, \
                 day DATE NOT NULL, score INTEGER, status TEXT)"
            ))
            .unwrap();
        for rows in (0..ROWS).collect::<Vec<_>>().chunks(300) {
            let rows = rows
                .iter()
                .map(|id| {
                    let score = if id % 4 == 0 {
                        "NULL".to_owned()
                    } else {
                        (id * 7 % 1000).to_string()
                    };
                    format!(
                        "({id}, {}, DATE '2024-01-01' + {}, {score}, '{}')",
                        id % 3,
                        id / 40,
                        ["new", "paid", "sent", "void", "done"][id % 5]
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            fixture
                .execute(&format!("INSERT INTO {table} VALUES {rows}"))
                .unwrap();
        }
    }
    for (index, keys) in [
        ("keyed_id", "(id)"),
        ("keyed_owner_day", "(owner, day)"),
        ("keyed_day", "(day)"),
        ("keyed_score", "(score)"),
    ] {
        fixture
            .execute(&format!("CREATE INDEX {index} ON keyed {keys}"))
            .unwrap();
    }
    fixture
}

fn counter(fixture: &SqlFixture, name: &str) -> u64 {
    fixture.cassie.metrics()["read_paths"][name]
        .as_u64()
        .unwrap()
}

/// Whether `query` returns the same rows from both tables, how many rows it
/// took from an index for that, and how many scans of `keyed` it did.
fn run(fixture: &SqlFixture, query: &str) -> (bool, u64, u64) {
    let named = counter(fixture, "index_candidate_rows");
    let scans = counter(fixture, "collection_scans");
    let keyed = fixture.rows(&query.replace("{t}", "keyed"));
    let read = (
        counter(fixture, "index_candidate_rows") - named,
        counter(fixture, "collection_scans") - scans,
    );
    let plain = fixture.rows(&query.replace("{t}", "plain"));
    (keyed == plain, read.0, read.1)
}

#[test]
fn should_read_the_first_rows_along_an_index() {
    // Arrange
    let fixture = tables("first_rows");
    let queries = [
        "SELECT id, status FROM {t} WHERE id > 77 AND status = 'paid' ORDER BY id LIMIT 20",
        "SELECT id, status FROM {t} WHERE status = 'paid' ORDER BY id DESC LIMIT 20",
        "SELECT * FROM {t} WHERE status <> 'void' ORDER BY id LIMIT 5 OFFSET 30",
        "SELECT id, upper(status) FROM {t} WHERE length(status) = 4 ORDER BY id LIMIT 7",
        "SELECT id, day FROM {t} WHERE owner = 1 AND status = 'paid' ORDER BY day DESC, id LIMIT 9",
        "SELECT id, day FROM {t} WHERE status = 'paid' ORDER BY day, id DESC LIMIT 15",
        "SELECT aliased.id FROM {t} AS aliased WHERE aliased.status = 'new' \
         ORDER BY aliased.id LIMIT 11",
        "SELECT id, score FROM {t} WHERE (score, id) > (100, 130) AND status = 'paid' \
         ORDER BY score, id LIMIT 6",
        "SELECT id, score FROM {t} WHERE (score, id) < (900, 130) \
         ORDER BY score DESC, id DESC LIMIT 6",
        "SELECT id, owner FROM {t} WHERE (id, owner) = (77, 2) ORDER BY id LIMIT 6",
        "SELECT id, score FROM {t} WHERE score > 100 AND status = 'sent' \
         ORDER BY score, id LIMIT 10",
        "SELECT id, score FROM {t} WHERE score IS NOT NULL AND status = 'sent' \
         ORDER BY score, id LIMIT 10",
    ];

    // Act
    let results = queries.map(|query| (query, run(&fixture, query)));

    // Assert
    for (query, (same_rows, named, scans)) in results {
        assert!(same_rows, "{query}");
        assert_eq!(scans, 0, "{query}");
        assert!((1..=130).contains(&named), "{named} rows for {query}");
    }
}

#[test]
fn should_sort_the_table_when_an_index_does_not_lead_to_the_rows() {
    // Arrange
    let fixture = tables("first_rows_elsewhere");
    let queries = [
        // Hardly any row passes.
        "SELECT id, status FROM {t} WHERE status = 'void' AND id % 1000 = 993 ORDER BY id LIMIT 5",
        // Rows without a score come first.
        "SELECT id, score FROM {t} WHERE status = 'new' ORDER BY score DESC, id LIMIT 5",
        "SELECT id, score FROM {t} WHERE status = 'new' ORDER BY score NULLS FIRST, id LIMIT 5",
        // The name of an output column wins over that of the table.
        "SELECT id AS day, day AS id FROM {t} WHERE status = 'new' ORDER BY day DESC LIMIT 5",
        "SELECT -id AS id FROM {t} WHERE status = 'new' ORDER BY id LIMIT 5",
        // Other rows than the first ones decide the result.
        "SELECT DISTINCT owner FROM {t} WHERE status = 'new' ORDER BY owner LIMIT 5",
        "SELECT id, count(*) OVER () FROM {t} WHERE status = 'new' ORDER BY id LIMIT 5",
        "SELECT day, count(*) FROM {t} WHERE status = 'new' GROUP BY day ORDER BY day LIMIT 5",
    ];

    // Act
    let different = queries
        .into_iter()
        .filter(|query| !run(&fixture, query).0)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(different, Vec::<&str>::new());
}

#[test]
fn should_return_rows_without_a_key_after_the_last_one_with_a_key() {
    // Arrange
    let fixture = sql_fixture(
        "first_rows_without_key",
        &[
            "CREATE TABLE keyed (id INTEGER, score INTEGER, status TEXT)",
            "CREATE INDEX keyed_score ON keyed (score)",
            "INSERT INTO keyed VALUES (1, 5, 'new'), (2, NULL, 'new'), (3, 4, 'new'), (4, 3, 'x')",
        ],
    );

    // Act
    let rows =
        fixture.rows("SELECT id, score + 0 FROM keyed WHERE status = 'new' ORDER BY score LIMIT 3");

    // Assert
    let ids = rows.iter().map(|row| row[0].clone()).collect::<Vec<_>>();
    assert_eq!(ids, [3, 1, 2].map(Value::Int64));
}

#[test]
fn should_not_miss_rows_that_an_index_leaves_out() {
    // Arrange
    let fixture = sql_fixture(
        "first_rows_left_out",
        &[
            "CREATE TABLE keyed (id INTEGER, score INTEGER, status TEXT)",
            "CREATE INDEX keyed_status_score ON keyed (status, score)",
            "INSERT INTO keyed VALUES (1, 5, 'a'), (2, NULL, 'a'), (3, 4, 'a'), (4, 3, 'b')",
        ],
    );

    // Act
    let rows = fixture.rows("SELECT id FROM keyed WHERE id > 0 ORDER BY status, id LIMIT 2");

    // Assert
    let ids = rows.iter().map(|row| row[0].clone()).collect::<Vec<_>>();
    assert_eq!(ids, [1, 2].map(Value::Int64));
}

#[test]
fn should_return_each_row_on_one_page_when_many_have_the_same_key() {
    // Arrange
    let fixture = tables("first_rows_pages");
    let page = |table: &str, order: &str, offset: usize| {
        fixture.rows(&format!(
            "SELECT id FROM {table} WHERE status <> 'void' ORDER BY {order} LIMIT 10 OFFSET {offset}"
        ))
    };

    // Act
    let pages = ["day", "day DESC", "owner", "owner DESC"].map(|order| {
        let rows = (0..6)
            .flat_map(|number| page("keyed", order, number * 10))
            .map(|row| format!("{row:?}"))
            .collect::<Vec<_>>();
        (order, rows)
    });

    // Assert
    for (order, rows) in pages {
        let distinct = rows.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(distinct.len(), 60, "{order}");
    }
}

#[test]
fn should_read_the_first_rows_of_a_column_table() {
    // Arrange
    let fixture = sql_fixture(
        "first_rows_of_columns",
        &[
            "CREATE TABLE keyed (id INTEGER, status TEXT) WITH (storage = column_store)",
            "INSERT INTO keyed SELECT n, CASE WHEN n % 3 = 0 THEN 'paid' ELSE 'new' END \
             FROM generate_series(1, 300) AS s(n)",
            "CREATE INDEX keyed_id ON keyed (id)",
        ],
    );

    // Act
    let rows =
        fixture.rows("SELECT id, status FROM keyed WHERE status = 'paid' ORDER BY id LIMIT 3");

    // Assert
    let ids = rows.iter().map(|row| row[0].clone()).collect::<Vec<_>>();
    assert_eq!(ids, [3, 6, 9].map(Value::Int64));
}

#[test]
fn should_place_staged_rows_among_the_first_ones() {
    // Arrange
    let fixture = tables("first_rows_staged");
    fixture.execute("BEGIN").unwrap();
    for table in ["plain", "keyed"] {
        for change in [
            format!("INSERT INTO {table} VALUES (-5, 1, '2020-01-01', 1, 'paid')"),
            format!("UPDATE {table} SET status = 'paid' WHERE id = 0"),
            format!("DELETE FROM {table} WHERE id = 1"),
            format!("UPDATE {table} SET id = 9000 WHERE id = 6"),
        ] {
            fixture.execute(&change).unwrap();
        }
    }

    // Act
    let forward = run(
        &fixture,
        "SELECT id, status FROM {t} WHERE status = 'paid' ORDER BY id LIMIT 5",
    );
    let backward = run(
        &fixture,
        "SELECT id, status FROM {t} WHERE status = 'paid' ORDER BY id DESC LIMIT 5",
    );

    // Assert
    assert!(forward.0);
    assert!(backward.0);
    assert_eq!((forward.2, backward.2), (0, 0));
}
