//! Open issues about hidden id: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2108.
#[test]
fn should_leave_the_hidden_row_id_out_of_whole_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p1 (k INT PRIMARY KEY, c INT)",
        "INSERT INTO p1 VALUES (1, 2)",
    ]);
    let script = [
        sql("SELECT row_to_json(q) FROM (SELECT * FROM p1) q").returns(&[r#"{"k":1,"c":2}"#]),
        sql("SELECT to_jsonb(q) FROM (SELECT p.*, 1 AS x FROM p1 p) q")
            .returns(&[r#"{"c": 2, "k": 1, "x": 1}"#]),
        sql("SELECT q FROM (SELECT * FROM p1) q").returns(&["(1,2)"]),
        sql("SELECT json_agg(q) FROM (SELECT * FROM p1) q").returns(&[r#"[{"k":1,"c":2}]"#]),
        sql("WITH q AS (SELECT * FROM p1) SELECT row_to_json(q) FROM q")
            .returns(&[r#"{"k":1,"c":2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2127.
#[test]
fn should_keep_a_user_column_called_id_with_an_underscore() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        r#"CREATE TABLE w1 (k INT PRIMARY KEY, "_ID" TEXT)"#,
        "INSERT INTO n1 VALUES (1, 7)",
        "INSERT INTO i1 VALUES (7, 'ann')",
        "INSERT INTO w1 VALUES (1, 'keep')",
    ]);
    let script = [
        sql("SELECT * FROM (SELECT k AS _id, u FROM n1) c CROSS JOIN i1")
            .names(&["_id", "u", "id", "email"])
            .types(&[23, 20, 23, 25])
            .returns(&["1|7|7|ann"]),
        sql("WITH c AS (SELECT k AS _id, u FROM n1) SELECT * FROM i1 CROSS JOIN c")
            .names(&["id", "email", "_id", "u"])
            .types(&[23, 25, 23, 20])
            .returns(&["7|ann|1|7"]),
        sql("SELECT * FROM (SELECT k AS _id, u FROM n1) c")
            .names(&["_id", "u"])
            .types(&[23, 20])
            .returns(&["1|7"]),
        sql("SELECT * FROM w1 CROSS JOIN i1")
            .names(&["k", "_ID", "id", "email"])
            .types(&[23, 25, 23, 25])
            .returns(&["1|keep|7|ann"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2144.
#[test]
fn should_count_only_declared_columns_in_a_recursive_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE bare (k INT PRIMARY KEY, u INT)",
        "INSERT INTO bare VALUES (1, 5)",
    ]);
    let statement = sql(
        "WITH RECURSIVE r(a, b) AS (SELECT * FROM bare UNION ALL SELECT a + 1, b FROM r WHERE \
         a < 3) SELECT * FROM r",
    )
    .returns(&["1|5", "2|5", "3|5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2160.
#[test]
fn should_leave_the_hidden_row_id_out_of_create_table_as() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b TEXT)",
        "INSERT INTO plain VALUES (1, 'x')",
        "CREATE TABLE copied AS SELECT * FROM plain",
    ]);
    let statement = sql(
        "SELECT column_name FROM information_schema.columns WHERE table_name = 'copied' ORDER \
         BY ordinal_position",
    )
    .returns(&["a", "b"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2182.
#[test]
fn should_count_only_declared_columns_in_a_materialized_view_column_list() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b INT)",
        "INSERT INTO plain VALUES (1, 2)",
        "CREATE MATERIALIZED VIEW mv (x, y) AS SELECT * FROM plain",
    ]);
    let statement = sql("SELECT x, y FROM mv").returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2199.
#[test]
fn should_leave_the_hidden_row_id_out_of_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (u INT PRIMARY KEY, v INT)",
        "CREATE TABLE k (u INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT * FROM t ORDER BY u")
            .names(&["u", "v"])
            .types(&[23, 23])
            .returns(&["1|10", "2|20"]),
        sql("INSERT INTO k SELECT * FROM t").completes("INSERT 0 2"),
        sql("SELECT * FROM t EXCEPT SELECT u, v FROM k").returns_nothing(),
        sql("SELECT * FROM t WHERE (u, v) IN (SELECT * FROM t) ORDER BY u")
            .returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2235.
#[test]
fn should_group_by_an_output_called_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE loose (k INT, w INT)",
        "INSERT INTO loose VALUES (1, 10), (2, 40), (3, 10)",
    ]);
    let statement = sql("SELECT w AS id, count(*) FROM loose GROUP BY id ORDER BY 1")
        .returns(&["10|2", "40|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2245.
#[test]
fn should_not_read_a_quoted_capital_id_as_id() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nn (k INT)", "INSERT INTO nn VALUES (1)"]);
    let statement = sql(r#"SELECT id FROM (SELECT *, 2 AS "ID" FROM nn) q"#).fails("42703");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2334.
#[test]
fn should_create_a_view_over_star_of_tables_without_an_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (a INT)",
        "CREATE TABLE t2 (b INT)",
        "INSERT INTO t1 VALUES (1)",
        "INSERT INTO t2 VALUES (2)",
    ]);
    let script = [
        sql("CREATE VIEW v AS SELECT * FROM t1, t2").completes("CREATE VIEW"),
        sql("SELECT * FROM v")
            .names(&["a", "b"])
            .types(&[23, 23])
            .returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2347.
#[test]
fn should_not_store_the_hidden_row_id_with_insert_select_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('a', 'b')",
        "CREATE TABLE h (x TEXT, y TEXT, z TEXT)",
    ]);
    let script = [
        sql("INSERT INTO h SELECT * FROM g").completes("INSERT 0 1"),
        sql("INSERT INTO h SELECT g.* FROM g").completes("INSERT 0 1"),
        sql("INSERT INTO h WITH w AS (SELECT * FROM g) SELECT * FROM w").completes("INSERT 0 1"),
        sql("SELECT x, y, z FROM h").returns(&["a|b|NULL", "a|b|NULL", "a|b|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2442.
#[test]
fn should_match_a_column_list_over_a_with_query_to_declared_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (m TEXT, x TEXT)",
        "INSERT INTO k VALUES ('b', 'c')",
    ]);
    let script = [
        sql(
            "WITH d AS (SELECT * FROM k) SELECT 1 AS hit WHERE 'b' IN (SELECT z.p FROM d z(p, \
             q))",
        )
        .returns(&["1"]),
        sql(
            "WITH d AS (SELECT * FROM k) SELECT (SELECT z.p FROM d z(p, q)), (SELECT z.q FROM \
             d z(p, q))",
        )
        .returns(&["b|c"]),
        sql(
            "WITH d AS (SELECT * FROM k) SELECT m FROM k WHERE EXISTS (SELECT 1 FROM d z(p, q) \
             WHERE z.p = k.m)",
        )
        .returns(&["b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2455.
#[test]
fn should_return_a_column_that_returning_calls_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y INT)",
        "CREATE TABLE h (p TEXT, q TEXT, r INT)",
    ]);
    let script = [
        sql("INSERT INTO g VALUES ('a', 1) RETURNING x AS id, *")
            .names(&["id", "x", "y"])
            .types(&[25, 25, 23])
            .returns(&["a|a|1"]),
        sql(
            "WITH m AS (UPDATE g SET y = 3 RETURNING x AS id, *) INSERT INTO h SELECT id, x, y \
             FROM m",
        )
        .completes("INSERT 0 1"),
        sql("SELECT p, q, r FROM h").returns(&["a|a|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2483.
#[test]
fn should_read_the_declared_id_of_the_second_table_of_a_using_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x TEXT, y TEXT)",
        "INSERT INTO g VALUES ('1', 'gy')",
        "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, z TEXT)",
        "INSERT INTO gi VALUES (7, '1', 'iz')",
    ]);
    let script = [
        sql("SELECT p, q, r, s FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s)")
            .returns(&["1|gy|7|iz"]),
        sql("SELECT count(*) FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE r = 7")
            .returns(&["1"]),
        sql("SELECT id FROM (SELECT * FROM g JOIN gi USING (x)) a").returns(&["7"]),
        sql("CREATE VIEW v AS SELECT * FROM g JOIN gi USING (x)").completes("CREATE VIEW"),
        sql("SELECT id FROM v").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_the_source_of_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("DELETE FROM k USING g a WHERE a.id IS NOT NULL").fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_an_unaliased_source_of_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("DELETE FROM k USING g WHERE g.id IS NOT NULL").fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_a_with_query_in_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2)",
    ]);
    let script = [
        sql("WITH w AS (SELECT * FROM g) DELETE FROM k USING w WHERE w.id IS NOT NULL")
            .fails("42703"),
        sql("SELECT count(*) FROM k").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_the_source_of_an_update() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("UPDATE k SET n = 1 FROM g a WHERE a.id IS NOT NULL").fails("42703"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|0", "2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_a_merge_source_before_updating_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("MERGE INTO k USING g a ON a.id IS NOT NULL WHEN MATCHED THEN UPDATE SET n = 1")
            .fails("42703"),
        sql("MERGE INTO k USING (SELECT * FROM g) a ON a.id IS NOT NULL WHEN MATCHED THEN UPDATE SET n = 1")
            .fails("42703"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|0", "2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2605.
#[test]
fn should_accept_a_table_star_beside_an_own_id_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, n TEXT)",
        "CREATE TABLE g (x TEXT, y INT)",
        "INSERT INTO k VALUES (1, 'a'), (2, 'b')",
        "INSERT INTO g VALUES ('p', 1), ('q', 2)",
    ]);
    let script = [
        sql("CREATE VIEW vs AS SELECT g.*, 2 AS id FROM g").completes("CREATE VIEW"),
        sql("SELECT x, y, id FROM vs ORDER BY x").returns(&["p|1|2", "q|2|2"]),
        sql(
            "UPDATE k SET n = a.x FROM (SELECT g.*, 1 AS \"ID\" FROM g) a WHERE id = 1 AND a.y \
             = 1",
        )
        .completes("UPDATE 1"),
        sql("WITH a AS (SELECT g.* FROM g) DELETE FROM k USING a WHERE id = 2")
            .completes("DELETE 1"),
        sql("SELECT id, n FROM k").returns(&["1|p"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2108.
#[test]
fn should_leave_the_hidden_row_id_out_of_whole_rows_over_joins() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, u BIGINT)",
        r#"CREATE TABLE qa (k INT, "Id" INT)"#,
        "INSERT INTO n1 VALUES (1, 7)",
        "INSERT INTO i1 VALUES (7, 70)",
        "INSERT INTO qa VALUES (1, 5)",
    ]);
    let script = [
        sql("WITH c AS (SELECT * FROM n1) SELECT to_jsonb(q) FROM (SELECT * FROM c JOIN i1 ON i1.id = c.u) q").returns(&[r#"{"k": 1, "u": 70, "id": 7}"#]),
        sql("SELECT to_jsonb(q) FROM (SELECT * FROM (SELECT a.* FROM n1 a) d JOIN qa ON qa.k = d.k) q").returns(&[r#"{"k": 1, "u": 7, "Id": 5}"#]),
        sql("SELECT to_jsonb(q) FROM (SELECT n1.* FROM n1) q").returns(&[r#"{"k": 1, "u": 7}"#]),
        sql("SELECT q.* FROM (SELECT * FROM n1 AS a) q").names(&["k", "u"]).returns(&["1|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2108.
#[test]
fn should_not_let_the_hidden_row_id_compete_with_a_declared_id() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE i2 (id INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE n2 (k INT PRIMARY KEY, extra TEXT)",
        "INSERT INTO n1 VALUES (1, 7)",
        "INSERT INTO i2 VALUES (3, 7)",
        "INSERT INTO n2 VALUES (1, 'e')",
        "CREATE VIEW v1 AS SELECT * FROM n1",
        "CREATE VIEW vn AS SELECT k, u FROM n1",
    ]);
    let script = [
        sql("SELECT d.id AS did, i2.id FROM (SELECT * FROM n1) d JOIN i2 ON i2.u = d.u").fails("42703"),
        sql("SELECT q.id FROM (SELECT * FROM v1 CROSS JOIN i2) q").returns(&["3"]),
        sql("SELECT * FROM vn AS s9 JOIN n2 ON n2.k = s9.k JOIN (VALUES (1, 901)) v(k, id) ON v.k = s9.k").names(&["k", "u", "k", "extra", "k", "id"]).types(&[23, 20, 23, 25, 23, 23]).returns(&["1|7|1|e|1|901"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2108.
#[test]
fn should_not_store_the_hidden_row_id_in_a_document_made_by_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "INSERT INTO n1 VALUES (1, 7)",
        "CREATE TABLE docs (body TEXT)",
    ]);
    let script = [
        sql("INSERT INTO docs SELECT (SELECT jsonb_agg(s) FROM (SELECT * FROM n1 x) s)::text")
            .completes("INSERT 0 1"),
        sql("SELECT body FROM docs").returns(&[r#"[{"k": 1, "u": 7}]"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2127.
#[test]
fn should_keep_an_id_with_an_underscore_by_name_as_well_as_in_the_whole_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
        r#"CREATE TABLE w1 (k INT PRIMARY KEY, "_ID" TEXT)"#,
        "INSERT INTO n1 VALUES (1, 7)",
        "INSERT INTO i1 VALUES (7, 'ann')",
        "INSERT INTO w1 VALUES (1, 'keep')",
    ]);
    let script = [
        sql("SELECT q._id, to_jsonb(q) FROM (SELECT k AS _id, u FROM n1) q")
            .returns(&[r#"1|{"u": 7, "_id": 1}"#]),
        sql("SELECT to_jsonb(q) FROM (SELECT * FROM w1 CROSS JOIN i1) q")
            .returns(&[r#"{"k": 1, "id": 7, "_ID": "keep", "email": "ann"}"#]),
        sql("SELECT * FROM (SELECT k AS _id, u FROM n1) c CROSS JOIN i1")
            .bind(&[])
            .names(&["_id", "u", "id", "email"])
            .returns(&["1|7|7|ann"]),
        sql("SELECT * FROM w1 CROSS JOIN i1")
            .bind(&[])
            .names(&["k", "_ID", "id", "email"])
            .returns(&["1|keep|7|ann"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2127.
#[test]
fn should_read_a_quoted_capital_underscore_id_across_a_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'a'), (2, 'b')",
        r#"CREATE TABLE u ("_ID" INT, "ID" INT, w TEXT)"#,
        "INSERT INTO u VALUES (7, 8, 'k')",
    ]);
    let script = [
        sql(r#"SELECT u."_ID" FROM g JOIN u ON true"#).returns(&["7", "7"]),
        sql("SELECT g.x, u.* FROM g JOIN u ON true ORDER BY g.x")
            .names(&["x", "_ID", "ID", "w"])
            .returns(&["1|7|8|k", "2|7|8|k"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2127.
#[test]
fn should_use_an_id_with_an_underscore_given_by_a_column_list() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (m TEXT, x TEXT)",
        "INSERT INTO k VALUES ('b', 'c')",
        r#"CREATE TABLE c (x INT, "X" INT)"#,
        "INSERT INTO c VALUES (1, 3)",
    ]);
    let script = [
        sql("SELECT _id, e FROM k z(_id, e)").returns(&["b|c"]),
        sql(r#"SELECT * FROM (SELECT x AS id, 1 AS "_id" FROM k) q"#)
            .names(&["id", "_id"])
            .returns(&["c|1"]),
        sql("SELECT p._id FROM c p(_id)").returns(&["1"]),
        sql(r#"SELECT p._id, p."X" FROM c p(_id)"#).returns(&["1|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2160.
#[test]
fn should_leave_the_hidden_row_id_out_of_select_into() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b TEXT)",
        "INSERT INTO plain VALUES (1, 'x')",
    ]);
    let script = [
        sql("SELECT * INTO copied FROM plain").succeeds(),
        sql("SELECT * FROM copied").names(&["a", "b"]).returns(&["1|x"]),
        sql("SELECT column_name FROM information_schema.columns WHERE table_name = 'copied' ORDER BY ordinal_position").returns(&["a", "b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2182.
#[test]
fn should_refuse_more_names_than_declared_columns_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b INT)",
        "INSERT INTO plain VALUES (1, 2)",
    ]);
    let script = [
        sql("CREATE MATERIALIZED VIEW m3 (x, y, z) AS SELECT * FROM plain").fails("42601"),
        sql("CREATE MATERIALIZED VIEW m1 (x) AS SELECT * FROM plain").succeeds(),
        sql("SELECT * FROM m1").names(&["x", "b"]).returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2199.
#[test]
fn should_leave_the_hidden_row_id_out_of_every_form_of_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (x TEXT)",
        "INSERT INTO one VALUES ('b')",
        "CREATE VIEW vo AS SELECT * FROM one",
        "CREATE TABLE k (m TEXT, x TEXT)",
        "INSERT INTO k VALUES ('b', 'c')",
        "CREATE VIEW w (p, q) AS SELECT * FROM k",
    ]);
    let script = [
        sql("SELECT one.* FROM one").names(&["x"]).returns(&["b"]),
        sql("TABLE one").names(&["x"]).returns(&["b"]),
        sql("SELECT * FROM vo").names(&["x"]).returns(&["b"]),
        sql("SELECT * FROM w").names(&["p", "q"]).returns(&["b|c"]),
        sql("SELECT * FROM one")
            .bind(&[])
            .names(&["x"])
            .returns(&["b"]),
        sql("SELECT (SELECT * FROM one)").returns(&["b"]),
        sql("SELECT 1 WHERE 'b' IN (SELECT * FROM one)").returns(&["1"]),
        sql("SELECT count(_id) FROM one").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2199.
#[test]
fn should_leave_the_hidden_row_id_out_of_returning_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (x TEXT, y TEXT)",
        "CREATE TABLE one (x TEXT)",
        "INSERT INTO one VALUES ('b')",
    ]);
    let script = [
        sql("INSERT INTO n VALUES (1, 2) RETURNING *")
            .names(&["x", "y"])
            .returns(&["1|2"]),
        sql("UPDATE n SET x = '3' RETURNING *")
            .names(&["x", "y"])
            .returns(&["3|2"]),
        sql("DELETE FROM n RETURNING *")
            .names(&["x", "y"])
            .returns(&["3|2"]),
        sql("WITH d AS (UPDATE one SET x = 'c' RETURNING *) SELECT id FROM d").fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2245.
#[test]
fn should_keep_a_quoted_capital_id_apart_from_id() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE u ("ID" INT, v INT)"#,
        "INSERT INTO u VALUES (5, 6)",
    ]);
    let script = [
        sql("SELECT row_to_json(a) FROM u a").returns(&[r#"{"ID":5,"v":6}"#]),
        sql("SELECT id FROM u").fails("42703"),
        sql(r#"CREATE MATERIALIZED VIEW m AS SELECT "ID", 1 AS id FROM u"#).succeeds(),
        sql("SELECT * FROM m")
            .names(&["ID", "id"])
            .returns(&["5|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2442.
#[test]
fn should_match_a_column_list_over_a_with_query_in_nested_query_forms() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (m TEXT, x TEXT)",
        "INSERT INTO k VALUES ('b', 'c')",
    ]);
    let script = [
        sql("WITH d AS (SELECT * FROM k) SELECT (SELECT (SELECT z.p FROM d z(p, q)))").returns(&["b"]),
        sql("WITH d AS (SELECT * FROM k) SELECT l.p FROM k, LATERAL (SELECT z.p FROM d z(p, q) WHERE z.p = k.m) l").returns(&["b"]),
        sql("WITH d AS (SELECT * FROM k) (SELECT z.p FROM d z(p, q)) UNION ALL (SELECT z.q FROM d z(p, q)) ORDER BY 1").returns(&["b", "c"]),
        sql("WITH RECURSIVE d AS (SELECT * FROM k), r(v) AS (SELECT z.p FROM d z(p, q) UNION SELECT v FROM r) SELECT v FROM r").returns(&["b"]),
        sql("WITH d AS (SELECT * FROM k) UPDATE k SET x = x WHERE 'b' IN (SELECT z.p FROM d z(p, q)) RETURNING m, x").returns(&["b|c"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_refuse_the_hidden_id_of_every_kind_of_source_of_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("DELETE FROM k USING (SELECT * FROM g) a WHERE a.id IS NOT NULL").fails("42703"),
        sql("UPDATE k SET n = 1 FROM g WHERE g.id IS NOT NULL").fails("42703"),
        sql("UPDATE k SET n = 1 FROM (SELECT * FROM g) a WHERE a.id IS NOT NULL").fails("42703"),
        sql("WITH w AS (SELECT * FROM g) UPDATE k SET n = 1 FROM w WHERE w.id IS NOT NULL").fails("42703"),
        sql("MERGE INTO k USING g ON g.id IS NOT NULL WHEN MATCHED THEN DELETE").fails("42703"),
        sql("WITH w AS (SELECT * FROM g) MERGE INTO k USING w ON w.id IS NOT NULL WHEN MATCHED THEN DELETE").fails("42703"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|0", "2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2535.
#[test]
fn should_read_a_plain_id_of_a_write_as_the_column_of_the_target() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE TABLE k (id INT PRIMARY KEY, n INT)",
        "INSERT INTO k VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("UPDATE k SET n = 5 FROM g WHERE id = 1").completes("UPDATE 1"),
        sql("DELETE FROM k USING g WHERE id = 2").completes("DELETE 1"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2605.
#[test]
fn should_accept_a_table_star_beside_an_own_id_in_reads_inserts_as_well_as_merges() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, n TEXT)",
        "CREATE TABLE g (x TEXT, y INT)",
        "INSERT INTO k VALUES (1, 'a'), (2, 'b')",
        "INSERT INTO g VALUES ('p', 1), ('q', 2)",
        "CREATE TABLE dst (a TEXT, b INT, c INT)",
    ]);
    let script = [
        sql("SELECT id, a.x FROM k, (SELECT g.* FROM g) a WHERE id = 1 ORDER BY x").returns(&["1|p", "1|q"]),
        sql("INSERT INTO dst SELECT a.x, a.y, id FROM (SELECT g.*, 3 AS id FROM g) a").completes("INSERT 0 2"),
        sql("SELECT a, b, c FROM dst ORDER BY a").returns(&["p|1|3", "q|2|3"]),
        sql("MERGE INTO k USING (SELECT g.* FROM g) a ON id = 1 AND a.y = 1 WHEN MATCHED THEN UPDATE SET n = a.x").completes("MERGE 1"),
        sql(r#"MERGE INTO k USING (SELECT g.*, 2 AS "ID" FROM g) a ON id = a."ID" AND a.y = 2 WHEN MATCHED THEN UPDATE SET n = a.x"#).completes("MERGE 1"),
        sql("SELECT id, n FROM k ORDER BY id").returns(&["1|p", "2|q"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2605.
#[test]
fn should_still_refuse_an_id_that_two_relations_declare() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, n TEXT)",
        "CREATE TABLE g (x TEXT, y INT)",
        "INSERT INTO k VALUES (1, 'a')",
        "INSERT INTO g VALUES ('p', 1)",
    ]);
    let script = [
        sql("SELECT id FROM (SELECT g.*, 1 AS id FROM g) a, k").fails("42702"),
        sql("UPDATE k SET n = 'z' FROM (SELECT g.*, 1 AS id FROM g) a WHERE id = 1").fails("42702"),
        sql("DELETE FROM k USING (SELECT g.*, 1 AS id FROM g) a WHERE id = 1").fails("42702"),
        sql("SELECT id, n FROM k").returns(&["1|a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
