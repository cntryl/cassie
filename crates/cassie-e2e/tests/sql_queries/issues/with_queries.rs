//! Open issues about with queries: each test shows the right answers.

use crate::support_sql_script::{answer_of, on, sql, Database};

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
        sql(
            "WITH c AS (SELECT * FROM src) SELECT held.id, (SELECT c.v FROM c WHERE c.id = \
             (SELECT max(d.id) FROM c d WHERE d.id = held.id)) FROM held ORDER BY 1",
        )
        .returns(&["1|100", "2|200"]),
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

/// Refs #2131.
#[test]
fn should_order_recursive_with_queries_by_what_they_read() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100), (2, 200), (3, 300)",
    ]);
    let script = [sql("WITH RECURSIVE a AS (SELECT id FROM b), b AS (SELECT id FROM src) SELECT count(*) FROM a").returns(&["3"]), sql("WITH RECURSIVE a AS (SELECT id FROM b), b AS (SELECT id FROM a) SELECT count(*) FROM a").fails("0A000"), sql("WITH a AS (SELECT id FROM b), b AS (SELECT id FROM src) SELECT count(*) FROM a").fails("42P01")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_refuse_to_read_a_write_without_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (id INT PRIMARY KEY, n INT)",
        "INSERT INTO g VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("WITH n AS (DELETE FROM g) SELECT * FROM n").fails("0A000"),
        sql("WITH n AS (DELETE FROM g) SELECT 1 FROM n").fails("0A000"),
        sql("SELECT count(*) FROM g").returns(&["2"]),
        sql("WITH n AS (DELETE FROM g WHERE id = 1) SELECT count(*) FROM g").returns(&["2"]),
        sql("SELECT id FROM g").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_bind_an_unused_with_query_inside_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100), (2, 200)",
    ]);
    let script = [sql("WITH a AS (SELECT id FROM src) SELECT 1 WHERE EXISTS (WITH b AS (SELECT id FROM a) SELECT 1)").returns(&["1"]), sql("WITH a AS (SELECT id FROM src) SELECT (WITH b AS (SELECT id FROM a) SELECT 1) FROM src").returns(&["1", "1"]), sql("WITH a AS (SELECT id FROM src) SELECT (WITH b AS (SELECT nope FROM a) SELECT 1)").fails("42703"), sql("WITH a AS (SELECT 1 / 0 AS id) SELECT (WITH b AS (SELECT id FROM a) SELECT 1)").returns(&["1"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_read_the_updated_row_two_queries_deep_beside_a_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100), (2, 200), (3, 300)",
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0), (2, 0)",
    ]);
    let script = [sql("UPDATE held SET v = (WITH c AS (SELECT * FROM src) SELECT max(c.v) FROM c WHERE c.id = (SELECT max(d.id) FROM c d WHERE d.id = held.id))").completes("UPDATE 2"), sql("SELECT id, v FROM held ORDER BY id").returns(&["1|100", "2|200"]), sql("UPDATE held SET v = (WITH c AS MATERIALIZED (SELECT id AS k, v FROM src) SELECT sum(c.v) FROM c WHERE c.k <> (SELECT max(d.k) FROM c d WHERE d.k = held.id))").completes("UPDATE 2"), sql("SELECT id, v FROM held ORDER BY id").returns(&["1|500", "2|400"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2155.
#[test]
fn should_read_a_later_with_query_in_front_of_a_table_of_its_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY)",
        "INSERT INTO src VALUES (1), (2), (3)",
        "CREATE TABLE b (id INT)",
    ]);
    let script = [sql(
        "WITH RECURSIVE a AS (SELECT id FROM b), b AS (SELECT id FROM src) SELECT \
             count(*) FROM a",
    )
    .returns(&["3"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2398.
#[test]
fn should_run_a_write_without_returning_below_a_write_in_merge_as_well_as_with_parameters() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y INT)",
        "INSERT INTO g VALUES (5, 0), (7, 8)",
    ]);
    let script = [
        sql(
            "WITH n AS (MERGE INTO g USING (VALUES (7)) v(x) ON g.x = v.x WHEN MATCHED \
             THEN UPDATE SET y = 9) SELECT 1",
        )
        .returns(&["1"]),
        sql("WITH n AS (INSERT INTO g VALUES (1, 1)) INSERT INTO g VALUES (2, 2)")
            .completes("INSERT 0 1"),
        sql("WITH n AS (DELETE FROM g WHERE x = 1) UPDATE g SET y = 3 WHERE x = 2")
            .completes("UPDATE 1"),
        sql("SELECT x, y FROM g ORDER BY x").returns(&["2|3", "5|0", "7|9"]),
        sql("WITH n AS (INSERT INTO g VALUES ($1, $2)) SELECT $1::int")
            .returns(&["40"])
            .bind(&["40", "41"]),
        sql("SELECT x, y FROM g WHERE x = 40").returns(&["40|41"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2398.
#[test]
fn should_check_the_privileges_of_a_write_without_returning_in_a_with_query() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE g (x INT)", "INSERT INTO g VALUES (1)"]);
    database.add_login("reader");
    let script = [
        sql("GRANT CONNECT ON DATABASE postgres TO reader").succeeds(),
        sql("GRANT USAGE ON SCHEMA public TO reader").succeeds(),
        sql("GRANT SELECT ON g TO reader").succeeds(),
        on("r", "WITH n AS (INSERT INTO g VALUES (2)) SELECT 1")
            .logged_in_as("reader")
            .fails("42501"),
        on("r", "WITH n AS (DELETE FROM g) SELECT 1")
            .logged_in_as("reader")
            .fails("42501"),
        sql("SELECT x FROM g").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2131.
#[test]
fn should_run_a_with_write_once_when_the_statement_waits_for_a_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (id INT)",
        "INSERT INTO held VALUES (1, 10)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 100 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "WITH w AS (INSERT INTO log VALUES (1) RETURNING id) UPDATE held SET v = v + \
             (SELECT id FROM w) WHERE id = 1",
        )
        .waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("UPDATE 1"),
        sql("SELECT v FROM held").returns(&["101"]),
        sql("SELECT id FROM log").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2131.
#[test]
fn should_refuse_a_with_write_whose_privilege_was_revoked_during_the_wait() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE log (id INT)",
        "INSERT INTO held VALUES (1, 10)",
    ]);
    database.add_login("writer");
    let script = [
        sql("GRANT CONNECT ON DATABASE postgres TO writer").succeeds(),
        sql("GRANT USAGE ON SCHEMA public TO writer").succeeds(),
        sql("GRANT SELECT, UPDATE ON held TO writer").succeeds(),
        sql("GRANT SELECT, INSERT ON log TO writer").succeeds(),
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE held SET v = 100 WHERE id = 1").completes("UPDATE 1"),
        on(
            "b",
            "WITH w AS (INSERT INTO log VALUES (1) RETURNING id) UPDATE held SET v = v + (SELECT \
             id FROM w) WHERE id = 1",
        )
        .logged_in_as("writer")
        .waits(),
        on("admin", "REVOKE UPDATE ON held FROM writer").succeeds(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").fails("42501"),
        sql("SELECT v FROM held").returns(&["100"]),
        sql("SELECT count(*) FROM log").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2571.
#[test]
fn should_keep_the_type_of_a_text_or_date_outer_column_in_a_recursive_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s TEXT, d DATE)",
        "INSERT INTO t VALUES (1, 'a', '2026-01-01'), (2, 'b', '2026-02-01')",
    ]);
    let script = [
        sql(
            "SELECT id, (WITH RECURSIVE r(x, n) AS (SELECT t.s, 1 UNION ALL SELECT x || \
             '+', n + 1 FROM r WHERE n < 3) SELECT max(x) FROM r) FROM t ORDER BY id",
        )
        .returns(&["1|a++", "2|b++"]),
        sql(
            "SELECT t.id, k.x FROM t, LATERAL (WITH RECURSIVE r(x, n) AS (SELECT t.d, 1 \
             UNION ALL SELECT x + 1, n + 1 FROM r WHERE n < 2) SELECT x FROM r) k ORDER \
             BY 1, 2",
        )
        .returns(&[
            "1|2026-01-01",
            "1|2026-01-02",
            "2|2026-02-01",
            "2|2026-02-02",
        ]),
        sql(
            "SELECT t.id, k.x FROM t, LATERAL (WITH RECURSIVE r(x, n) AS (SELECT t.s, 1 \
             UNION ALL SELECT x || '+', n + 1 FROM r WHERE n < 2) SELECT x FROM r) k \
             ORDER BY 1, 2",
        )
        .returns(&["1|a", "1|a+", "2|b", "2|b+"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2623.
#[test]
fn should_accept_not_materialized_on_a_with_query_with_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT PRIMARY KEY, v INT)",
        "INSERT INTO s VALUES (1, 9), (2, 10), (3, 100)",
    ]);
    let script = [
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT k, v FROM s WHERE EXISTS (SELECT 1 FROM \
             s b WHERE b.k = s.k)) SELECT * FROM c ORDER BY k",
        )
        .returns(&["1|9", "2|10", "3|100"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT k, (SELECT max(v) FROM s) AS m FROM s) \
             SELECT * FROM c ORDER BY k",
        )
        .returns(&["1|100", "2|100", "3|100"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT k FROM s WHERE k IN (SELECT k FROM s \
             WHERE v > 9)) SELECT * FROM c ORDER BY k",
        )
        .returns(&["2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2893.
#[test]
fn should_accept_a_subquery_in_the_reader_of_a_not_materialized_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE u (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
        "INSERT INTO u VALUES (2), (3), (4)",
    ]);
    let script = [
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT id FROM t) SELECT id FROM c WHERE id IN \
             (SELECT id FROM u) ORDER BY id",
        )
        .returns(&["2", "3"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT id FROM t) SELECT id, (SELECT max(id) FROM u) \
             FROM c ORDER BY id",
        )
        .returns(&["1|4", "2|4", "3|4"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT id FROM t) SELECT id FROM c WHERE EXISTS \
             (SELECT 1 FROM u WHERE u.id = c.id) ORDER BY id",
        )
        .returns(&["2", "3"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT id FROM t) SELECT id FROM c WHERE id = \
             (SELECT max(id) FROM c)",
        )
        .returns(&["3"]),
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT id, v FROM t), d AS NOT MATERIALIZED (SELECT \
             v FROM c WHERE id IN (SELECT id FROM u)) SELECT sum(v) FROM d",
        )
        .returns(&["50"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2893.
#[test]
fn should_read_a_not_materialized_with_query_that_cannot_be_expanded() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 10), (3, 30)",
    ]);
    let script = [
        sql(
            "WITH c AS NOT MATERIALIZED (SELECT v FROM t) SELECT v + 1 AS n, count(*) FROM c \
             GROUP BY n ORDER BY n",
        )
        .returns(&["11|2", "31|1"]),
        sql(
            "WITH c(a, b) AS NOT MATERIALIZED (SELECT * FROM t) SELECT a FROM c WHERE b = 10 \
             ORDER BY a",
        )
        .returns(&["1", "2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
