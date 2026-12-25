//! Open issues about with queries: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2131.
#[test]
fn should_run_a_volatile_with_query_of_a_write_once() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE q",
        "CREATE TABLE log (id INT PRIMARY KEY, n INT)",
    ]);
    let statement = sql(
        "WITH s AS (SELECT nextval('q') AS n) INSERT INTO log SELECT n, n FROM s RETURNING id, \
         (SELECT n FROM s)",
    )
    .returns(&["1|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2131.
#[test]
fn should_read_one_data_changing_with_query_from_another() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE log (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE copy (id INT PRIMARY KEY)",
    ]);
    let script = [
        sql(
            "WITH a AS (INSERT INTO log VALUES (4, 1) RETURNING id), b AS (INSERT INTO copy \
             SELECT id FROM a RETURNING id) SELECT id FROM b",
        )
        .returns(&["4"]),
        sql("SELECT id FROM copy").returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2155.
#[test]
fn should_resolve_with_names_in_unused_or_forward_references() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY)",
        "INSERT INTO src VALUES (1), (2), (3)",
    ]);
    let script = [
        sql(
            "WITH a AS (SELECT id FROM src) SELECT (WITH b AS (SELECT id FROM a) SELECT 1) AS \
             one",
        )
        .returns(&["1"]),
        sql(
            "WITH RECURSIVE a AS (SELECT id FROM b), b AS (SELECT id FROM src) SELECT count(*) \
             FROM a",
        )
        .returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2156.
#[test]
fn should_let_the_first_of_two_data_changing_with_queries_win_a_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (5, 50)",
    ]);
    let script = [
        sql(
            "WITH u AS (UPDATE held SET v = 1000 WHERE id = 5 RETURNING id), w AS (UPDATE held \
             SET v = 2000 WHERE id = 5 RETURNING id) SELECT (SELECT count(*) FROM u), (SELECT \
             count(*) FROM w)",
        )
        .returns(&["1|0"]),
        sql("SELECT v FROM held WHERE id = 5").returns(&["1000"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2270.
#[test]
fn should_accept_coalesce_over_an_aggregate_of_a_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
        "INSERT INTO a VALUES (1, 5), (2, 7)",
    ]);
    let script = [
        sql(
            "WITH x AS (SELECT id FROM a), b AS (SELECT coalesce(max(id), 0) AS m FROM x) \
             SELECT m FROM b",
        )
        .returns(&["2"]),
        sql(
            "WITH RECURSIVE x AS (SELECT id FROM a), c AS (SELECT coalesce(min(id), 0) AS i \
             FROM x UNION ALL SELECT i + 1 FROM c WHERE i < 3) SELECT i FROM c",
        )
        .returns(&["1", "2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2348.
#[test]
fn should_correlate_a_subquery_over_a_with_query_that_is_read_twice() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0), (2, 0)",
        "INSERT INTO src VALUES (1, 100), (2, 200)",
    ]);
    let script = [
        sql(
            "WITH c AS (SELECT * FROM src) UPDATE held SET v = (SELECT c.v FROM c WHERE c.id = \
             (SELECT max(d.id) FROM c d WHERE d.id = held.id))",
        )
        .completes("UPDATE 2"),
        sql("SELECT id, v FROM held ORDER BY id").returns(&["1|100", "2|200"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2398.
#[test]
fn should_accept_a_write_without_returning_in_a_with_query() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE g (x INT, y INT)"]);
    let script = [
        sql("WITH n AS (INSERT INTO g VALUES (5, 6)) SELECT 1").returns(&["1"]),
        sql("WITH n AS (UPDATE g SET y = 0 WHERE x = 5) SELECT 1").returns(&["1"]),
        sql(
            "WITH w AS (SELECT 7 AS x, 8 AS y), n AS (INSERT INTO g SELECT * FROM w) SELECT \
             count(*) FROM w",
        )
        .returns(&["1"]),
        sql("SELECT x, y FROM g ORDER BY x").returns(&["5|0", "7|8"]),
        sql("WITH n AS (DELETE FROM g) SELECT * FROM n").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2435.
#[test]
fn should_keep_the_column_types_of_a_data_changing_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, d DATE, ts TIMESTAMP)",
        "CREATE TABLE z (id INT PRIMARY KEY, d DATE, ts TIMESTAMP)",
    ]);
    let script = [
        sql(
            "WITH x AS (INSERT INTO a VALUES (1, '2026-01-02', '2026-01-02 03:04:05') \
             RETURNING *) INSERT INTO z(id, d) SELECT id, d + 1 FROM x",
        )
        .completes("INSERT 0 1"),
        sql(
            "WITH x AS (UPDATE a SET id = 2 RETURNING *) INSERT INTO z(id, ts) SELECT id, ts + \
             interval '1 day' FROM x",
        )
        .completes("INSERT 0 1"),
        sql("WITH x AS (DELETE FROM a RETURNING *) INSERT INTO z(id, d) SELECT 3, d - 1 FROM x")
            .completes("INSERT 0 1"),
        sql("SELECT * FROM z ORDER BY id").returns(&[
            "1|2026-01-03|NULL",
            "2|NULL|2026-01-03 03:04:05",
            "3|2026-01-01|NULL",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2571.
#[test]
fn should_read_an_outer_column_in_the_first_part_of_a_recursive_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2)",
    ]);
    let script = [
        sql(
            "SELECT id, (WITH RECURSIVE r(x) AS (SELECT t.id UNION ALL SELECT x + 1 FROM r \
             WHERE x < 3) SELECT max(x) FROM r) FROM t ORDER BY id",
        )
        .returns(&["1|3", "2|3"]),
        sql(
            "SELECT t.id, k.x FROM t, LATERAL (WITH RECURSIVE r(x) AS (SELECT t.id UNION ALL \
             SELECT x + 1 FROM r WHERE x < 3) SELECT x FROM r) k ORDER BY 1, 2",
        )
        .returns(&["1|1", "1|2", "1|3", "2|2", "2|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2572.
#[test]
fn should_track_a_cycle_when_the_recursive_part_selects_star() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT * FROM r) CYCLE a SET c USING p \
             SELECT * FROM r",
        )
        .returns(&["1|f|{(1)}", "1|t|{(1),(1)}"]),
        sql(
            "WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT r.* FROM r) CYCLE a SET c USING \
             p SELECT * FROM r",
        )
        .returns(&["1|f|{(1)}", "1|t|{(1),(1)}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2572.
#[test]
fn should_track_a_search_when_the_recursive_part_selects_star() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT * FROM r) SEARCH DEPTH FIRST BY \
             a SET s CYCLE a SET c USING p SELECT * FROM r",
        )
        .returns(&["1|{(1)}|f|{(1)}", "1|{(1),(1)}|t|{(1),(1)}"]),
        sql(
            "WITH RECURSIVE r(a) AS (SELECT 1 UNION ALL SELECT * FROM r) SEARCH BREADTH FIRST \
             BY a SET s CYCLE a SET c USING p SELECT * FROM r",
        )
        .returns(&["1|(0,1)|f|{(1)}", "1|(1,1)|t|{(1),(1)}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
