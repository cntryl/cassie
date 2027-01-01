//! The 22 queries of TPC-H at scale factor 0.01, compared with PostgreSQL 19.

use crate::support_sql_script::{sql, Database};

/// `COPY` holds every row of a statement in memory, so the largest table comes
/// in parts. See #2766.
const ROWS_PER_COPY: usize = 10_000;

macro_rules! tables {
    ($($name:literal),+) => {
        [$(($name, include_bytes!(concat!("../corpus/tpch/", $name, ".csv.zst")).as_slice())),+]
    };
}

macro_rules! queries {
    ($($name:literal),+) => {
        [$((
            include_str!(concat!("../corpus/tpch/", $name, ".sql")),
            include_str!(concat!("../corpus/tpch/", $name, ".txt")),
        )),+]
    };
}

/// Creates the tables and copies their rows.
fn loaded() -> Database {
    let schema = include_str!("../corpus/tpch/schema.sql");
    let mut database = Database::with(&schema.lines().collect::<Vec<_>>());
    let tables = tables![
        "region", "nation", "supplier", "customer", "part", "partsupp", "orders", "lineitem"
    ];
    for (table, packed) in tables {
        let rows = String::from_utf8(zstd::decode_all(packed).expect("unpack a table"))
            .expect("UTF-8 rows");
        let copy = format!("COPY {table} FROM STDIN WITH (FORMAT csv, DELIMITER '|')");
        let lines = rows.split_inclusive('\n').collect::<Vec<_>>();
        let parts = lines
            .chunks(ROWS_PER_COPY)
            .map(|part| {
                sql(&copy)
                    .copy_input(part.concat())
                    .completes(&format!("COPY {}", part.len()))
            })
            .collect::<Vec<_>>();
        let failure = database.differences(&parts);
        assert!(failure.is_empty(), "{failure}");
    }
    database
}

/// Refs #2767
#[test]
fn should_answer_the_tpch_queries_like_postgresql() {
    // Arrange
    let mut database = loaded();
    let script = queries![
        "q01", "q02", "q03", "q04", "q05", "q06", "q07", "q08", "q09", "q10", "q11", "q12", "q13",
        "q14", "q15", "q16", "q17", "q18", "q19", "q20", "q21", "q22"
    ]
    .map(|(query, rows)| sql(query).returns(&rows.lines().collect::<Vec<_>>()));

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
