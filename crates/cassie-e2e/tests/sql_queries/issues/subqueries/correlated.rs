//! Correlated expressions, nested names and subqueries in writes.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2355.
#[test]
fn should_read_an_outer_column_inside_values_in_writes_as_well_as_exists() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT PRIMARY KEY, w INT)",
        "INSERT INTO s VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT (SELECT q.b FROM (VALUES (s.k)) q(b)) FROM s ORDER BY s.k")
            .returns(&["1", "2"]),
        sql(
            "SELECT s.k FROM s WHERE EXISTS (SELECT 1 FROM (SELECT public.s.k AS a) q \
             WHERE q.a = 2)",
        )
        .returns(&["2"]),
        sql("UPDATE s SET w = (SELECT q.a * 100 FROM (VALUES (s.k)) q(a))").completes("UPDATE 2"),
        sql("SELECT k, w FROM s ORDER BY k").returns(&["1|100", "2|200"]),
        sql(
            "UPDATE s SET w = t.y FROM (SELECT 1 AS k) z, LATERAL (VALUES (z.k + 5)) \
             t(y) WHERE s.k = z.k",
        )
        .completes("UPDATE 1"),
        sql("DELETE FROM s WHERE EXISTS (SELECT 1 FROM (VALUES (s.k)) q(a) WHERE q.a = 2)")
            .completes("DELETE 1"),
        sql("SELECT k, w FROM s").returns(&["1|6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2413.
#[test]
fn should_compare_whole_rows_with_in_the_select_list_as_well_as_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'a'), (2, 'b')",
        "CREATE TABLE ids (id INT, v INT)",
        "INSERT INTO ids VALUES (1, 5), (2, 6)",
    ]);
    let script = [
        sql("SELECT count(*) FROM g o WHERE o IN (SELECT k FROM g k)").returns(&["2"]),
        sql("SELECT (SELECT count(*) FROM g k WHERE k = o) FROM g o ORDER BY x")
            .returns(&["1", "1"]),
        sql(
            "SELECT count(*) FROM ids o WHERE EXISTS (SELECT 1 FROM ids k WHERE k = o \
             AND k.id = 1)",
        )
        .returns(&["1"]),
        sql("UPDATE g SET y = 'z' WHERE EXISTS (SELECT 1 FROM g k WHERE k = g AND k.x = 1)")
            .completes("UPDATE 1"),
        sql("SELECT x, y FROM g ORDER BY x").returns(&["1|z", "2|b"]),
        sql("DELETE FROM g WHERE EXISTS (SELECT 1 FROM g k WHERE k = g AND k.x = 2)")
            .completes("DELETE 1"),
        sql("SELECT x, y FROM g").returns(&["1|z"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2560.
#[test]
fn should_refuse_an_insert_from_a_subquery_that_compares_an_integer_with_text() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE item (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE tag (id INT PRIMARY KEY, item_id TEXT)",
        "INSERT INTO item VALUES (1, 10)",
        "INSERT INTO tag VALUES (1, '1')",
        "CREATE TABLE sink (id INT)",
    ]);
    let script = [
        sql(
            "INSERT INTO sink SELECT id FROM item WHERE EXISTS (SELECT 1 FROM tag WHERE \
             tag.item_id = item.id)",
        )
        .fails("42883"),
        sql("SELECT count(*) FROM sink").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2560.
#[test]
fn should_compare_types_that_have_an_operator_in_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE item (id INT PRIMARY KEY)",
        "CREATE TABLE tag (id INT PRIMARY KEY, t TEXT, big BIGINT, num NUMERIC, vc \
             VARCHAR(5), ts TIMESTAMP, d DATE)",
        "INSERT INTO item VALUES (1), (2)",
        "INSERT INTO tag VALUES (1, '1', 1, 1.0, '1', '2026-01-01', '2026-01-01'), \
             (2, '2', 2, 2, '2', '2026-01-02', '2026-01-02')",
    ]);
    let script = [
        sql("SELECT id FROM item WHERE id IN (SELECT big FROM tag) ORDER BY id")
            .returns(&["1", "2"]),
        sql("SELECT id FROM item WHERE id = ANY (SELECT num FROM tag) ORDER BY id")
            .returns(&["1", "2"]),
        sql(
            "SELECT id FROM item WHERE EXISTS (SELECT 1 FROM tag WHERE tag.big = \
             item.id) ORDER BY id",
        )
        .returns(&["1", "2"]),
        sql("SELECT id FROM tag WHERE t IN (SELECT vc FROM tag) ORDER BY id").returns(&["1", "2"]),
        sql("SELECT id FROM tag WHERE d IN (SELECT ts FROM tag) ORDER BY id").returns(&["1", "2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2562.
#[test]
fn should_find_an_outer_alias_column_in_exists_as_well_as_in_subqueries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql(
            "SELECT x.k FROM (VALUES (1), (3)) x(k) WHERE EXISTS (SELECT 1 FROM t WHERE \
             id = k) ORDER BY 1",
        )
        .returns(&["1"]),
        sql(
            "SELECT x.k FROM (VALUES (1), (3)) x(k) WHERE k IN (SELECT id FROM t WHERE \
             id = k) ORDER BY 1",
        )
        .returns(&["1"]),
        sql("SELECT x.k, (SELECT n FROM t WHERE id = k) FROM (SELECT id FROM t) x(k) ORDER BY 1")
            .returns(&["1|10", "2|20"]),
        sql(
            "SELECT v, (SELECT n FROM t WHERE id = v) FROM generate_series(1, 2) g(v) \
             ORDER BY 1",
        )
        .returns(&["1|10", "2|20"]),
        sql(
            "SELECT x.k, y.z FROM unnest(ARRAY[1, 2]) x(k), LATERAL (SELECT n AS z FROM \
             t WHERE id = k) y ORDER BY 1",
        )
        .returns(&["1|10", "2|20"]),
        sql(
            "SELECT x.k, y.n FROM (VALUES (1)) x(k), LATERAL (SELECT n FROM t WHERE id = \
             nope) y",
        )
        .fails("42703"),
        sql("SELECT x.k, (SELECT n FROM t WHERE id = nope) FROM (VALUES (1)) x(k)").fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_read_the_outer_column_at_every_depth_as_well_as_in_every_form() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE customers (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO customers VALUES (1, 10), (2, 20), (3, NULL)",
        "CREATE TABLE stores (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO stores VALUES (5, 10)",
        "CREATE TABLE other (id INT PRIMARY KEY, area INT)",
        "INSERT INTO other VALUES (5, 10)",
        "CREATE TABLE regions (id INT PRIMARY KEY, open BOOLEAN)",
        "INSERT INTO regions VALUES (10, true), (20, false)",
    ]);
    let script = [
        sql(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER \
             BY 1",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM other s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER \
             BY 1",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE NOT EXISTS (SELECT 1 FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER \
             BY 1",
        )
        .returns(&["2", "3"]),
        sql(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE EXISTS (SELECT 1 FROM stores z WHERE \
             r.id = c.region_id AND r.open))) ORDER BY 1",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE c.id = ANY (SELECT c.id FROM stores s \
             WHERE EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) \
             ORDER BY 1",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM stores s JOIN \
             other o ON o.id = s.id WHERE EXISTS (SELECT 1 FROM regions r WHERE r.id = \
             c.region_id AND r.open)) ORDER BY 1",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_give_an_unqualified_name_to_the_closest_table_that_has_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE customers (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO customers VALUES (1, 10), (2, 20), (3, NULL)",
        "CREATE TABLE stores (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO stores VALUES (5, 10)",
        "CREATE TABLE regions (id INT PRIMARY KEY, open BOOLEAN)",
        "INSERT INTO regions VALUES (10, true), (20, false)",
    ]);
    let script = [sql(
        "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = region_id AND r.open)) ORDER \
             BY 1",
    )
    .returns(&["1", "2", "3"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2618.
#[test]
fn should_accept_a_sorted_output_alias_in_every_write_with_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE v (vid INT PRIMARY KEY, vk TEXT, vx INT)",
        "INSERT INTO v VALUES (1, 'a', 10), (2, 'b', 20), (3, 'c', 30)",
    ]);
    let script = [
        sql(
            "UPDATE v SET vx = (SELECT s.vx AS o FROM v s WHERE v.vx <= s.vx ORDER BY 1 \
             DESC LIMIT 1) FROM (SELECT 1) z",
        )
        .completes("UPDATE 3"),
        sql("SELECT vid, vx FROM v ORDER BY vid").returns(&["1|30", "2|30", "3|30"]),
        sql("UPDATE v SET vx = vid * 10").completes("UPDATE 3"),
        sql(
            "INSERT INTO v VALUES (1, 'a', 0) ON CONFLICT (vid) DO UPDATE SET vx = \
             (SELECT s.vx AS o FROM v s WHERE v.vx <= s.vx ORDER BY 1 DESC LIMIT 1)",
        )
        .completes("INSERT 0 1"),
        sql("SELECT vid, vx FROM v ORDER BY vid").returns(&["1|30", "2|20", "3|30"]),
        sql("UPDATE v SET vx = vid * 10").completes("UPDATE 3"),
        sql(
            "MERGE INTO v USING (VALUES (2)) m(k) ON v.vid = m.k WHEN MATCHED THEN \
             UPDATE SET vx = (SELECT s.vx AS o FROM v s WHERE v.vx <= s.vx ORDER BY 1 \
             DESC LIMIT 1)",
        )
        .completes("MERGE 1"),
        sql("SELECT vid, vx FROM v ORDER BY vid").returns(&["1|10", "2|30", "3|30"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2467.
/// One choice for the bare name `s` cannot be right in both places at once.
#[test]
fn should_read_each_table_of_one_name_with_its_own_columns() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE DATABASE o1").completes("CREATE DATABASE"),
        sql("CREATE DATABASE o2").completes("CREATE DATABASE"),
        on("b", "CREATE TABLE s (x INT)")
            .in_database("o1")
            .completes("CREATE TABLE"),
        on("b", "INSERT INTO s VALUES (1)")
            .in_database("o1")
            .completes("INSERT 0 1"),
        on("c", "CREATE TABLE s (k INT, i INT)")
            .in_database("o2")
            .completes("CREATE TABLE"),
        on("c", "INSERT INTO s VALUES (2, 22)")
            .in_database("o2")
            .completes("INSERT 0 1"),
        on("b", "SELECT (SELECT b.x FROM s b)")
            .in_database("o1")
            .returns(&["1"]),
        on("c", "SELECT (SELECT b.i FROM s b)")
            .in_database("o2")
            .returns(&["22"]),
        on(
            "c",
            "SELECT k FROM s o WHERE EXISTS (SELECT 1 FROM s b WHERE b.i = o.i)",
        )
        .in_database("o2")
        .returns(&["2"]),
        on(
            "b",
            "SELECT x FROM s o WHERE EXISTS (SELECT 1 FROM s b WHERE b.x = o.x)",
        )
        .in_database("o1")
        .returns(&["1"]),
        sql("CREATE SCHEMA one").completes("CREATE SCHEMA"),
        sql("CREATE SCHEMA two").completes("CREATE SCHEMA"),
        sql("CREATE TABLE one.s (x INT)").completes("CREATE TABLE"),
        sql("CREATE TABLE two.s (i INT)").completes("CREATE TABLE"),
        sql("INSERT INTO one.s VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO two.s VALUES (22)").completes("INSERT 0 1"),
        sql("SET search_path = one").completes("SET"),
        sql("SELECT (SELECT b.x FROM s b)").returns(&["1"]),
        sql("SET search_path = two").completes("SET"),
        sql("SELECT (SELECT b.i FROM s b)").returns(&["22"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
