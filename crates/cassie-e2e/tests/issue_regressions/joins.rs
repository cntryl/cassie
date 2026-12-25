//! Open issues about joins: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2255.
#[test]
fn should_keep_the_shared_type_of_a_using_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (k INT, x INT)",
        "CREATE TABLE t2 (k BIGINT, y INT)",
        "CREATE TABLE t3 (k INT, y INT)",
    ]);
    let statement =
        sql("SELECT * FROM (SELECT *, 2 AS id FROM t1 JOIN t2 USING (k) JOIN t3 ON t3.y = t2.y) s")
            .names(&["k", "x", "y", "k", "y", "id"])
            .types(&[20, 23, 23, 23, 23, 23])
            .returns_nothing();

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2255.
#[test]
fn should_keep_a_widened_using_key_when_the_right_row_is_missing() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (k INT, x INT)",
        "CREATE TABLE t2 (k BIGINT, y INT)",
        "CREATE TABLE t3 (k INT, z INT)",
        "INSERT INTO t1 VALUES (9, 1)",
        "INSERT INTO t3 VALUES (5, 2)",
    ]);
    let statement =
        sql("SELECT * FROM (SELECT *, 2 AS id FROM t1 LEFT JOIN t2 USING (k) CROSS JOIN t3) s")
            .names(&["k", "x", "y", "k", "z", "id"])
            .types(&[20, 23, 23, 23, 23, 23])
            .returns(&["9|1|NULL|5|2|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2255.
#[test]
fn should_join_using_a_key_called_id_beside_another_id_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (id INT, x INT)",
        "CREATE TABLE t2 (id BIGINT, y INT)",
        "CREATE TABLE t3 (id INT, y INT)",
        "INSERT INTO t1 VALUES (1, 2)",
        "INSERT INTO t2 VALUES (1, 3)",
        "INSERT INTO t3 VALUES (4, 3)",
    ]);
    let statement = sql(
        "SELECT * FROM (SELECT *, 2 AS id FROM t1 JOIN t2 USING (id) JOIN t3 ON t3.y = t2.y) s",
    )
    .names(&["id", "x", "y", "id", "y", "id"])
    .types(&[20, 23, 23, 23, 23, 23])
    .returns(&["1|2|3|4|3|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2527.
#[test]
fn should_join_a_table_to_unnest_of_an_outer_column_with_on() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE c (id INT PRIMARY KEY, arr INT[])",
        "INSERT INTO c VALUES (1, '{2,1}'), (2, '{3}')",
        "CREATE TABLE t2 (id INT PRIMARY KEY, n TEXT)",
        "INSERT INTO t2 VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    ]);
    let script = [
        sql(
            "SELECT (SELECT count(*) FROM unnest(c.arr) AS cols(colid) JOIN t2 ON cols.colid = \
             t2.id) FROM c ORDER BY id",
        )
        .returns(&["2", "1"]),
        sql(
            "SELECT array(SELECT t2.n FROM unnest(c.arr) WITH ORDINALITY cols(colid, i) JOIN \
             t2 ON cols.colid = t2.id ORDER BY cols.i) FROM c ORDER BY id",
        )
        .returns(&["{b,a}", "{c}"]),
        sql(
            "SELECT id FROM c WHERE EXISTS (SELECT 1 FROM unnest(c.arr) AS u(v) JOIN t2 ON \
             t2.id = u.v WHERE t2.n = 'a')",
        )
        .returns(&["1"]),
        sql(
            "SELECT id FROM c WHERE EXISTS (SELECT 1 FROM t2 JOIN unnest(c.arr) AS u(v) ON \
             u.v = t2.id WHERE t2.n = 'a')",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2532.
#[test]
fn should_read_the_nearest_alias_in_a_lateral_derived_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE users (id INT PRIMARY KEY)",
        "CREATE TABLE posts (uid INT)",
        "INSERT INTO users VALUES (1)",
        "INSERT INTO posts VALUES (1)",
    ]);
    let statement = sql("SELECT u.id, p.m FROM users u LEFT JOIN LATERAL (\
         SELECT q.m FROM (SELECT * FROM posts p WHERE p.uid = u.id) p \
         LEFT JOIN LATERAL (SELECT v.id AS m FROM (SELECT id FROM users v WHERE v.id = p.uid) v) q \
         ON true) p ON true")
    .returns(&["1|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2532.
#[test]
fn should_find_the_outer_column_when_nested_lateral_queries_reuse_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE du (id INT PRIMARY KEY, n TEXT)",
        "INSERT INTO du VALUES (1, 'A'), (2, 'B')",
        "CREATE TABLE dp (id INT PRIMARY KEY, uid INT, t TEXT)",
        "INSERT INTO dp VALUES (1, 1, 'p'), (2, 1, 'q')",
    ]);
    let statement = sql(
        "select \"du\".\"id\", \"du_posts\".\"data\" as \"posts\" from \"du\" \"du\"\nleft \
         join lateral (\nselect json_agg(json_build_array(\"du_posts\".\"id\", \
         \"du_posts_user\".\"data\")) as \"data\"\nfrom (select * from \"dp\" \"du_posts\" \
         where \"du_posts\".\"uid\" = \"du\".\"id\" limit 1) \"du_posts\"\nleft join lateral \
         (\nselect json_build_array(\"du_posts_user\".\"id\") as \"data\"\nfrom (select * from \
         \"du\" \"du_posts_user\" where \"du_posts_user\".\"id\" = \"du_posts\".\"uid\" limit \
         1) \"du_posts_user\"\n) \"du_posts_user\" on true\n) \"du_posts\" on true\norder by \
         \"du\".\"id\"",
    )
    .returns(&["1|[[1, [1]]]", "2|NULL"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2619.
#[test]
fn should_use_the_column_type_of_each_derived_table_in_a_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE orders (id INT PRIMARY KEY, total INT)",
        "INSERT INTO orders VALUES (1, 10), (2, 20)",
        "CREATE TABLE names (id INT PRIMARY KEY, label TEXT)",
        "INSERT INTO names VALUES (1, 'a'), (2, 'b')",
        "CREATE TABLE plain (id INT PRIMARY KEY, v TEXT)",
        "INSERT INTO plain VALUES (1, 'a'), (2, 'b')",
    ]);
    let script = [
        sql(
            "SELECT a.v FROM (SELECT id, total AS v FROM orders) a JOIN (SELECT id, label AS v \
             FROM names) b ON b.id = a.id WHERE a.v > 5 ORDER BY a.id",
        )
        .returns(&["10", "20"]),
        sql(
            "WITH a AS (SELECT id, total AS v FROM orders), b AS (SELECT id, label AS v FROM \
             names) SELECT a.v FROM a JOIN b ON b.id = a.id WHERE a.v > 5 ORDER BY a.id",
        )
        .returns(&["10", "20"]),
        sql(
            "SELECT a.v + 1 FROM (SELECT id, total AS v FROM orders) a JOIN (SELECT id, label \
             AS v FROM names) b ON b.id = a.id ORDER BY a.id",
        )
        .returns(&["11", "21"]),
        sql(
            "SELECT a.v FROM (SELECT id, label AS v FROM names) a JOIN (SELECT id, total AS v \
             FROM orders) b ON b.id = a.id WHERE a.v = 'a'",
        )
        .returns(&["a"]),
        sql(
            "SELECT a.v FROM (SELECT id, label AS v FROM names) a JOIN (SELECT id, total AS v \
             FROM orders) b ON b.id = a.id WHERE a.v LIKE 'a%'",
        )
        .returns(&["a"]),
        sql(
            "SELECT a.v FROM (SELECT id, total AS v FROM orders) a JOIN plain b ON b.id = a.id \
             WHERE a.v IN (10, 30)",
        )
        .returns(&["10"]),
        sql(
            "SELECT a.v FROM (SELECT id, total AS v FROM orders) a JOIN (SELECT id, label AS v \
             FROM names) b ON b.id = a.id WHERE a.v > $1",
        )
        .declare(&[23])
        .bind(&["15"])
        .returns(&["20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2621.
#[test]
fn should_give_an_outer_column_of_a_lateral_subquery_its_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE o (id INT PRIMARY KEY, total INT, d DATE)",
        "INSERT INTO o VALUES (1, 10, '2024-01-01'), (2, 20, '2024-01-02')",
    ]);
    let script = [
        sql(
            "SELECT o.id, x.t FROM o CROSS JOIN LATERAL (SELECT o.total AS t) x WHERE x.t > 5 \
             ORDER BY o.id",
        )
        .returns(&["1|10", "2|20"]),
        sql("SELECT o.id, x.t + 1 FROM o CROSS JOIN LATERAL (SELECT o.d AS t) x ORDER BY o.id")
            .returns(&["1|2024-01-02", "2|2024-01-03"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A row that a join fills up has no value for a column that the source calls
/// `column1`, whatever the other side holds under that name.
#[test]
fn should_fill_up_the_columns_of_generated_sources_with_nulls() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "SELECT a.x, b.y FROM (VALUES (1), (2)) AS a(x) FULL JOIN (VALUES (2), (3)) AS b(y) \
             ON a.x = b.y ORDER BY 1, 2",
        )
        .returns(&["1|NULL", "2|2", "NULL|3"]),
        sql(
            "SELECT a.x, g FROM (VALUES (1), (2)) AS a(x) LEFT JOIN generate_series(2, 3) AS g \
             ON a.x = g ORDER BY 1",
        )
        .returns(&["1|NULL", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The list of an alias may name only the first columns of a table.
#[test]
fn should_rename_the_columns_of_a_joined_table_with_an_alias_list() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE l (x INT, z INT)",
        "CREATE TABLE r (y INT, w TEXT)",
        "INSERT INTO l VALUES (1, 8), (2, 9)",
        "INSERT INTO r VALUES (2, 'q'), (3, 's')",
    ]);
    let script = [
        sql("SELECT * FROM l AS k(a) ORDER BY a")
            .names(&["a", "z"])
            .returns(&["1|8", "2|9"]),
        sql("SELECT a, w FROM l k(a) FULL JOIN r AS s(b) ON a = b ORDER BY 1, 2")
            .returns(&["1|NULL", "2|q", "NULL|s"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
