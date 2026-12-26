//! Open issues about subqueries: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2202.
#[test]
fn should_compute_with_an_outer_column_that_a_derived_table_passes_on() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT, w INT)",
        "INSERT INTO s VALUES (7, 70)",
    ]);
    let script = [
        sql("SELECT s.k, (SELECT q.a FROM (SELECT s.k AS a) q) FROM s").returns(&["7|7"]),
        sql("SELECT s.k, (SELECT q.a + 1 FROM (SELECT s.k AS a) q) FROM s").returns(&["7|8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2355.
#[test]
fn should_read_an_outer_column_inside_values() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (k INT PRIMARY KEY, w INT)",
        "INSERT INTO s VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT (SELECT q.a + 1 FROM (VALUES (s.k)) q(a)) FROM s ORDER BY s.k")
            .returns(&["2", "3"]),
        sql("SELECT (SELECT q.a FROM (VALUES (k)) q(a)) FROM s ORDER BY s.k").returns(&["1", "2"]),
        sql("SELECT (SELECT q.a FROM (VALUES (s.k + 1)) q(a)) FROM s ORDER BY s.k")
            .returns(&["2", "3"]),
        sql("SELECT s.k FROM s WHERE EXISTS (SELECT 1 FROM (VALUES (s.k)) q(a) WHERE q.a = 2)")
            .returns(&["2"]),
        sql(
            "SELECT (SELECT (SELECT q.a FROM (VALUES (s.k)) q(a)) FROM s WHERE s.k = 2) \
             FROM s ORDER BY s.k",
        )
        .returns(&["2", "2"]),
        sql("SELECT (SELECT q.a FROM (SELECT public.s.k AS a) q) FROM public.s ORDER BY 1")
            .returns(&["1", "2"]),
        sql(
            "SELECT * FROM s AS o CROSS JOIN LATERAL (SELECT \"public\".s.w AS z FROM s) l \
             ORDER BY 1, 3",
        )
        .returns(&["1|10|10", "1|10|20", "2|20|10", "2|20|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2413.
#[test]
fn should_compare_a_whole_row_of_the_outer_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'a'), (2, 'b')",
        "CREATE VIEW v AS SELECT x, y FROM g",
    ]);
    let script = [
        sql("SELECT count(*) FROM g WHERE EXISTS (SELECT 1 FROM g k WHERE k = g)").returns(&["2"]),
        sql("SELECT count(*) FROM v WHERE EXISTS (SELECT 1 FROM v k WHERE k = v)").returns(&["2"]),
        sql("SELECT count(*) FROM g WHERE EXISTS (SELECT 1 FROM g k WHERE k = g AND k.x = 1)")
            .returns(&["1"]),
        sql("SELECT count(*) FROM g o WHERE NOT EXISTS (SELECT 1 FROM g k WHERE k = o)")
            .returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2467.
#[test]
fn should_read_the_table_of_a_subquery_from_the_current_database() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DATABASE o1",
        "CREATE DATABASE o2",
        "CREATE DATABASE o3",
        "CREATE DATABASE o4",
    ]);
    let script = [
        on("b", "CREATE TABLE s (x INT)")
            .in_database("o1")
            .completes("CREATE TABLE"),
        on("b", "CREATE TABLE t (x INT)")
            .in_database("o1")
            .completes("CREATE TABLE"),
        on("b", "CREATE TABLE u (x INT)")
            .in_database("o1")
            .completes("CREATE TABLE"),
        on("c", "CREATE TABLE s (x INT)")
            .in_database("o2")
            .completes("CREATE TABLE"),
        on("c", "CREATE TABLE t (x INT)")
            .in_database("o2")
            .completes("CREATE TABLE"),
        on("c", "CREATE TABLE u (x INT)")
            .in_database("o2")
            .completes("CREATE TABLE"),
        on("d", "CREATE TABLE s (x INT)")
            .in_database("o3")
            .completes("CREATE TABLE"),
        on("d", "CREATE TABLE t (x INT)")
            .in_database("o3")
            .completes("CREATE TABLE"),
        on("d", "CREATE TABLE u (x INT)")
            .in_database("o3")
            .completes("CREATE TABLE"),
        on("e", "CREATE TABLE s (k INT, i INT)")
            .in_database("o4")
            .completes("CREATE TABLE"),
        on("e", "INSERT INTO s VALUES (2, 22)")
            .in_database("o4")
            .completes("INSERT 0 1"),
        on("e", "CREATE TABLE t (k INT, i INT)")
            .in_database("o4")
            .completes("CREATE TABLE"),
        on("e", "INSERT INTO t VALUES (2, 22)")
            .in_database("o4")
            .completes("INSERT 0 1"),
        on("e", "CREATE TABLE u (k INT, i INT)")
            .in_database("o4")
            .completes("CREATE TABLE"),
        on("e", "INSERT INTO u VALUES (2, 22)")
            .in_database("o4")
            .completes("INSERT 0 1"),
        on("e", "SELECT (SELECT b.i FROM s b)")
            .in_database("o4")
            .returns(&["22"]),
        on("e", "SELECT (SELECT b.i FROM t b)")
            .in_database("o4")
            .returns(&["22"]),
        on("e", "SELECT (SELECT b.i FROM u b)")
            .in_database("o4")
            .returns(&["22"]),
        on("e", "SELECT (SELECT b.i FROM u b JOIN t c ON c.i = b.i)")
            .in_database("o4")
            .returns(&["22"]),
        on("b", "SELECT (SELECT b.i FROM u b)")
            .in_database("o1")
            .fails("42703"),
        on(
            "e",
            "SELECT k FROM s o WHERE EXISTS (SELECT 1 FROM s b WHERE b.i = o.i)",
        )
        .in_database("o4")
        .returns(&["2"]),
        on("e", "SELECT k FROM t WHERE i = (SELECT max(b.i) FROM t b)")
            .in_database("o4")
            .returns(&["2"]),
        on("e", "CREATE VIEW v AS SELECT (SELECT b.i FROM u b) AS i")
            .in_database("o4")
            .completes("CREATE VIEW"),
        on("e", "SELECT i FROM v")
            .in_database("o4")
            .returns(&["22"]),
        on(
            "e",
            "UPDATE s SET k = 3 WHERE i = (SELECT max(b.i) FROM s b)",
        )
        .in_database("o4")
        .completes("UPDATE 1"),
        on(
            "e",
            "DELETE FROM t WHERE EXISTS (SELECT 1 FROM t b WHERE b.i = t.i)",
        )
        .in_database("o4")
        .completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2560.
#[test]
fn should_refuse_to_compare_an_integer_with_a_text_column_of_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE item (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE tag (id INT PRIMARY KEY, item_id TEXT, d DATE)",
        "INSERT INTO item VALUES (1, 10), (2, 20)",
        "INSERT INTO tag (id, item_id) VALUES (1, '1'), (2, '2')",
    ]);
    let script = [
        sql("SELECT id FROM item WHERE id IN (SELECT item_id FROM tag)").fails("42883"),
        sql("SELECT id FROM item WHERE id NOT IN (SELECT item_id FROM tag)").fails("42883"),
        sql("SELECT id FROM item WHERE id = ANY (SELECT item_id FROM tag)").fails("42883"),
        sql("SELECT id FROM item WHERE id <> ALL (SELECT item_id FROM tag)").fails("42883"),
        sql("SELECT id FROM item WHERE (id, n) IN (SELECT item_id, 10 FROM tag)").fails("42883"),
        sql("SELECT id FROM tag WHERE item_id IN (SELECT id FROM item)").fails("42883"),
        sql("SELECT id FROM tag WHERE d IN (SELECT item_id FROM tag)").fails("42883"),
        sql("SELECT id, (SELECT count(*) FROM tag WHERE tag.item_id = item.id) FROM item")
            .fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2560.
#[test]
fn should_refuse_a_write_that_compares_an_integer_with_a_text_column_of_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE item (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE tag (id INT PRIMARY KEY, item_id TEXT)",
        "INSERT INTO item VALUES (1, 10), (2, 20)",
        "INSERT INTO tag (id, item_id) VALUES (1, '1'), (2, '2')",
    ]);
    let script = [
        sql(
            "UPDATE item SET n = 0 WHERE NOT EXISTS (SELECT 1 FROM tag WHERE tag.item_id = \
             item.id)",
        )
        .fails("42883"),
        sql("SELECT id, n FROM item ORDER BY id").returns(&["1|10", "2|20"]),
        sql("DELETE FROM item WHERE NOT EXISTS (SELECT 1 FROM tag WHERE tag.item_id = item.id)")
            .fails("42883"),
        sql("SELECT count(*) FROM item").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2560.
#[test]
fn should_refuse_incompatible_subquery_comparisons_before_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (n INT)",
        "INSERT INTO target VALUES (1)",
        "CREATE TABLE text_rows (value TEXT)",
        "INSERT INTO text_rows VALUES ('1')",
    ]);
    let script = [
        sql("SELECT 1 WHERE 1 IN (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 WHERE 1 NOT IN (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 WHERE 1 = ANY (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 WHERE 1 <> ALL (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 WHERE 1 = (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 WHERE EXISTS (SELECT 1 FROM text_rows WHERE 1 = value)").fails("42883"),
        sql("SELECT 1 WHERE (1, 1) = (SELECT 1, value FROM text_rows)").fails("42883"),
        sql("UPDATE target SET n = 2 WHERE n = ANY (SELECT value FROM text_rows)").fails("42883"),
        sql("DELETE FROM target WHERE n = (SELECT value FROM text_rows)").fails("42883"),
        sql("INSERT INTO target SELECT 2 WHERE 2 = (SELECT value FROM text_rows)").fails("42883"),
        sql("SELECT 1 = (SELECT 1::SMALLINT)").returns(&["t"]),
        sql("SELECT 1 WHERE 1 = ANY (SELECT 1::BIGINT)").returns(&["1"]),
        sql("SELECT 1 WHERE 1 = ANY (SELECT 1::NUMERIC)").returns(&["1"]),
        sql("SELECT 'a' WHERE 'a' = ANY (SELECT 'a'::VARCHAR)").returns(&["a"]),
        sql("SELECT 1 WHERE DATE '2020-01-01' = ANY (SELECT TIMESTAMP '2020-01-01')")
            .returns(&["1"]),
        sql("UPDATE target SET n = n + 1 WHERE n = ANY (SELECT value::INT FROM text_rows)")
            .completes("UPDATE 1"),
        sql("SELECT n FROM target").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_preserve_outer_null_with_different_middle_name_through_any_all() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE outer_rows (id INT PRIMARY KEY, num INT)",
        "INSERT INTO outer_rows VALUES (1, NULL), (2, 5)",
        "CREATE TABLE middle_rows (outer_id INT, alternate INT, candidate INT)",
        "INSERT INTO middle_rows VALUES (1, 7, 9), (1, 8, 9), (2, 7, 5), (2, 8, 5)",
        "CREATE TABLE leaf_rows (id INT)",
        "INSERT INTO leaf_rows VALUES (1)",
    ]);
    // The fixed cases pair NULL and non-NULL outer values with both
    // quantifiers. They are not the separate generated PostgreSQL comparison.
    // For the NULL outer row, alternate values 7 and 8 make each correlated
    // `<> ALL` subquery non-empty, so the result is NULL rather than vacuously
    // true. PostgreSQL 18 §9.24.5 defines ALL over an empty subquery as true.
    let predicates = [
        "o.num = ANY (SELECT x.candidate FROM middle_rows x WHERE x.outer_id = o.id)",
        "o.num <> ALL (SELECT y.alternate FROM middle_rows y WHERE \
         y.outer_id = o.id AND y.alternate <> m.alternate)",
    ];
    let mut script = predicates
        .map(|predicate| {
            sql(&format!(
                "SELECT o.id FROM outer_rows o WHERE EXISTS (SELECT 1 FROM middle_rows m \
                 WHERE m.outer_id = o.id AND EXISTS (SELECT 1 FROM leaf_rows l WHERE {predicate})) \
                 ORDER BY o.id"
            ))
            .returns(&["2"])
        })
        .to_vec();
    script.push(
        sql(
            "SELECT o.id FROM outer_rows o WHERE o.num IS NULL AND EXISTS (SELECT 1 \
           FROM middle_rows m WHERE m.outer_id = o.id AND EXISTS (SELECT 1 FROM leaf_rows l \
           WHERE o.num = ANY (SELECT x.candidate FROM middle_rows x WHERE x.outer_id = o.id)))",
        )
        .returns(&[]),
    );

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_cross_nested_correlation_forms_by_middle_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE customers (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO customers VALUES (1, NULL), (2, 10), (3, 20)",
        "CREATE TABLE stores_same (id INT, region_id INT)",
        "INSERT INTO stores_same VALUES (1, 20)",
        "CREATE TABLE stores_other (id INT, market_region INT)",
        "INSERT INTO stores_other VALUES (1, 20)",
        "CREATE TABLE regions (id INT PRIMARY KEY, open BOOLEAN)",
        "INSERT INTO regions VALUES (10, true), (20, false)",
    ]);
    let cases: [(&str, &[&str], &[&str]); 6] = [
        (
            "EXISTS (SELECT 1 FROM {middle} s WHERE EXISTS (SELECT 1 FROM regions r \
             WHERE r.id = region_id AND r.open))",
            &[],
            &["2"],
        ),
        (
            "NOT EXISTS (SELECT 1 FROM {middle} s WHERE EXISTS (SELECT 1 FROM regions r \
             WHERE r.id = region_id AND r.open))",
            &["1", "2", "3"],
            &["1", "3"],
        ),
        (
            "c.region_id IN (SELECT r.id FROM regions r WHERE EXISTS (SELECT 1 FROM {middle} s \
             WHERE r.id = region_id AND r.open))",
            &[],
            &["2"],
        ),
        (
            "c.region_id = (SELECT max(r.id) FROM regions r WHERE EXISTS (SELECT 1 FROM {middle} s \
             WHERE r.id = region_id AND r.open))",
            &[],
            &["2"],
        ),
        (
            "c.region_id = ANY (SELECT r.id FROM regions r WHERE EXISTS (SELECT 1 FROM {middle} s \
             WHERE r.id = region_id AND r.open))",
            &[],
            &["2"],
        ),
        (
            "EXISTS (SELECT 1 FROM {middle} s WHERE c.region_id <> ALL (SELECT r.id FROM regions r \
             WHERE r.id = region_id AND r.open))",
            &["1", "2", "3"],
            &["1", "3"],
        ),
    ];
    let mut script = Vec::new();
    for (middle, same_name) in [("stores_same", true), ("stores_other", false)] {
        for (predicate, same_expected, other_expected) in cases {
            let expected = if same_name {
                same_expected
            } else {
                other_expected
            };
            let predicate = predicate.replace("{middle}", middle);
            let query = format!("SELECT c.id FROM customers c WHERE {predicate} ORDER BY c.id");
            script.push(sql(&query).returns(expected));
        }
    }
    // The unqualified inner `region_id` resolves to the same-named middle
    // column for `stores_same`, and to the outer customer column for
    // `stores_other`. This generated matrix does not satisfy the separate
    // PostgreSQL 18.6 comparison criterion because no 18.6 oracle or comparison
    // API is available in this worktree.

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2562.
#[test]
fn should_find_an_outer_column_named_by_a_values_alias_by_its_bare_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql(
            "SELECT x.k, y.n FROM (VALUES (1), (2)) x(k), LATERAL (SELECT n FROM t WHERE t.id \
             = k) y ORDER BY 1",
        )
        .returns(&["1|10", "2|20"]),
        sql(
            "SELECT x.k, y.n FROM (VALUES (1), (2)) x(k) LEFT JOIN LATERAL (SELECT n FROM t \
             WHERE id = k) y ON true ORDER BY 1",
        )
        .returns(&["1|10", "2|20"]),
        sql(
            "SELECT x.k, y.n FROM (VALUES (1), (2)) x(k), LATERAL (SELECT k * 10 AS n) y ORDER \
             BY 1",
        )
        .returns(&["1|10", "2|20"]),
        sql("SELECT x.k, (SELECT n FROM t WHERE id = k) FROM (VALUES (1), (3)) x(k) ORDER BY 1")
            .returns(&["1|10", "3|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2562.
#[test]
fn should_find_an_outer_column_named_by_a_function_by_its_bare_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql(
            "SELECT d FROM generate_series(1, 4) d WHERE NOT EXISTS (SELECT 1 FROM t WHERE \
             t.id = d) ORDER BY 1",
        )
        .returns(&["3", "4"]),
        sql("SELECT v, (SELECT n FROM t WHERE id = v) FROM unnest(ARRAY[1, 2]) v ORDER BY 1")
            .returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2562.
#[test]
fn should_find_an_outer_column_named_by_a_table_alias_by_its_bare_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
        "CREATE TABLE o (id INT PRIMARY KEY, a INT)",
        "INSERT INTO o VALUES (1, 1)",
    ]);
    let statement =
        sql("SELECT x.k, y.z FROM o x(i, k), LATERAL (SELECT n AS z FROM t WHERE id = k) y")
            .returns(&["1|10"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_read_a_qualified_outer_column_two_subquery_levels_down() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE customers (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO customers VALUES (1, 10), (2, 20)",
        "CREATE TABLE stores (id INT PRIMARY KEY, region_id INT)",
        "INSERT INTO stores VALUES (5, 10)",
        "CREATE TABLE regions (id INT PRIMARY KEY, open BOOLEAN)",
        "INSERT INTO regions VALUES (10, true), (20, false)",
    ]);
    let script = [
        sql(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM stores s WHERE EXISTS \
             (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER BY c.id",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE NOT EXISTS (SELECT 1 FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER BY \
             c.id",
        )
        .returns(&["2"]),
        sql(
            "SELECT c.id FROM customers c WHERE 5 IN (SELECT s.id FROM stores s WHERE EXISTS \
             (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER BY c.id",
        )
        .returns(&["1"]),
        sql(
            "SELECT c.id FROM customers c WHERE 5 = (SELECT max(s.id) FROM stores s WHERE \
             EXISTS (SELECT 1 FROM regions r WHERE r.id = c.region_id AND r.open)) ORDER BY \
             c.id",
        )
        .returns(&["1"]),
        sql(
            "SELECT o.id FROM customers o WHERE EXISTS (SELECT 1 FROM customers m WHERE EXISTS \
             (SELECT 1 FROM regions WHERE m.region_id < o.region_id)) ORDER BY o.id",
        )
        .returns(&["2"]),
        sql(
            "DELETE FROM customers WHERE id IN (SELECT c.id FROM customers c WHERE EXISTS \
             (SELECT 1 FROM stores s WHERE EXISTS (SELECT 1 FROM regions r WHERE r.id = \
             c.region_id AND r.open)))",
        )
        .completes("DELETE 1"),
        sql("SELECT id FROM customers").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2616.
#[test]
fn should_resolve_nested_any_all_to_nearest_same_named_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE outer_rows (id INT PRIMARY KEY, num INT)",
        "INSERT INTO outer_rows VALUES (1, NULL), (2, 5)",
        "CREATE TABLE middle_rows (outer_id INT, num INT)",
        "INSERT INTO middle_rows VALUES (1, 7), (1, 8), (2, 5)",
        "CREATE TABLE leaf_rows (id INT)",
        "INSERT INTO leaf_rows VALUES (1)",
    ]);
    let statement = sql(
        "SELECT o.id FROM outer_rows o WHERE EXISTS (SELECT 1 FROM middle_rows m \
         WHERE m.outer_id = o.id AND EXISTS (SELECT 1 FROM leaf_rows l WHERE \
         num = ANY (SELECT x.num FROM middle_rows x WHERE x.outer_id = o.id AND x.num = m.num) \
         AND num <> ALL (SELECT x.num FROM middle_rows x WHERE x.outer_id = o.id AND x.num <> m.num))) \
         ORDER BY o.id",
    )
    .returns(&["1", "2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2618.
#[test]
fn should_accept_an_output_alias_in_a_sorted_subquery_of_set() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE v (vid INT PRIMARY KEY, vk TEXT, vx INT)",
        "INSERT INTO v VALUES (1, 'a', 10), (2, 'b', 20), (3, 'c', 30)",
    ]);
    let script = [
        sql(
            "UPDATE v SET vx = (SELECT s.vx AS o FROM v s WHERE v.vx <= s.vx ORDER BY 1 DESC \
             LIMIT 1)",
        )
        .completes("UPDATE 3"),
        sql("SELECT vid, vx FROM v ORDER BY vid").returns(&["1|30", "2|30", "3|30"]),
        sql("UPDATE v SET vx = vid * 10").completes("UPDATE 3"),
        sql(
            "UPDATE v SET vx = (SELECT s.vx AS o FROM v s WHERE v.vx <= s.vx ORDER BY o DESC \
             LIMIT 1)",
        )
        .completes("UPDATE 3"),
        sql("SELECT vid, vx FROM v ORDER BY vid").returns(&["1|30", "2|30", "3|30"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_read_a_bare_column_from_two_queries_out() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100), (2, 200)",
        "CREATE TABLE other (id INT PRIMARY KEY, w INT)",
        "INSERT INTO other VALUES (1, 7)",
    ]);
    let script = [sql("SELECT (SELECT (SELECT v)) FROM src ORDER BY id").returns(&["100", "200"]), sql("SELECT (SELECT (SELECT (SELECT v + w)) FROM other) FROM src ORDER BY src.id").returns(&["107", "207"]), sql("SELECT id FROM src WHERE EXISTS (SELECT FROM other WHERE EXISTS (SELECT 1 WHERE v = 200)) ORDER BY id").returns(&["2"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_refuse_an_ambiguous_name_two_queries_deep() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 10)",
    ]);
    let script = [
        sql(
            "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = (SELECT (SELECT v))",
        )
        .fails("42702"),
        sql("SELECT v FROM held").returns(&["10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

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
