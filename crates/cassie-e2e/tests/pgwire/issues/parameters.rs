//! Open issues about parameters: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2149.
#[test]
fn should_type_a_parameter_beside_an_outer_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE b (k INT PRIMARY KEY, c INT)",
        "INSERT INTO a VALUES (1, 2), (2, 3)",
        "INSERT INTO b VALUES (2, 3), (3, 4)",
    ]);
    let statement = sql(
        "SELECT a.u FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.k > $1 AND a.k > $2) ORDER BY \
         1",
    )
    .bind(&["0", "0"])
    .parameter_types(&[23, 23])
    .returns(&["2", "3"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2149.
#[test]
fn should_type_a_parameter_beside_a_renamed_star_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (k INT PRIMARY KEY, u BIGINT)",
        "CREATE TABLE b (k INT PRIMARY KEY, c INT)",
        "INSERT INTO a VALUES (1, 2), (2, 3)",
        "INSERT INTO b VALUES (2, 3), (3, 4)",
    ]);
    let script = [
        sql(
            "SELECT * FROM (SELECT p.*, q.* FROM a p, b q WHERE q.k = p.u) d(x, y, z, w) WHERE \
             w = $1",
        )
        .bind(&["3"])
        .parameter_types(&[23])
        .returns(&["1|2|2|3"]),
        sql(
            "WITH s AS (SELECT p.*, q.* FROM a p, b q WHERE q.k = p.u) SELECT * FROM s d(x, y, \
             z, w) WHERE w = $1",
        )
        .bind(&["3"])
        .parameter_types(&[23])
        .returns(&["1|2|2|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2203.
#[test]
fn should_type_a_parameter_beside_a_column_named_with_its_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tw (k INT PRIMARY KEY, v INT)",
        "INSERT INTO tw VALUES (2, 5)",
    ]);
    let statement = sql("SELECT v FROM tw WHERE public.tw.k = $1")
        .bind(&["2"])
        .parameter_types(&[23])
        .returns(&["5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2267.
#[test]
fn should_treat_undeclared_parameters_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE p (id INT)"]);
    let script = [
        sql("SELECT (SELECT count(*) + $1 FROM p)")
            .bind(&["5"])
            .parameter_types(&[20])
            .returns(&["5"]),
        sql("SELECT concat_ws(',', $1, 'x')")
            .bind(&["5"])
            .fails("42P18"),
        sql("SELECT concat_ws($1, 'a', 'b')")
            .bind(&["/"])
            .parameter_types(&[25])
            .returns(&["a/b"]),
        sql("SET work_mem = $1").bind(&["5"]).fails("42601"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2268.
#[test]
fn should_type_a_parameter_beside_a_calculation() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE h (id INT PRIMARY KEY, v INT, n NUMERIC, f FLOAT, d DATE)",
        "INSERT INTO h VALUES (1, 4, 4, 4, '2024-01-01')",
    ]);
    let script = [
        sql("SELECT id FROM h WHERE v + 1 = $1")
            .bind(&["5"])
            .parameter_types(&[23])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE v * 2 > $1")
            .bind(&["5"])
            .parameter_types(&[23])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE -v < $1")
            .bind(&["5"])
            .parameter_types(&[23])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE v % 2 = $1")
            .bind(&["0"])
            .parameter_types(&[23])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE n * 2 = $1")
            .bind(&["8"])
            .parameter_types(&[1700])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE f + n > $1")
            .bind(&["5"])
            .parameter_types(&[701])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE abs(v) = $1")
            .bind(&["4"])
            .parameter_types(&[23])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE d + 1 = $1")
            .bind(&["2024-01-02"])
            .parameter_types(&[1082])
            .returns(&["1"]),
        sql("SELECT id FROM h WHERE v BETWEEN $1 AND $2 + 1")
            .bind(&["1", "5"])
            .parameter_types(&[23, 23])
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2304.
#[test]
fn should_type_a_parameter_in_coalesce_over_an_aggregate_of_a_with_query() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)"]);
    let statement = sql("WITH x AS (SELECT id FROM t) SELECT coalesce(max(id), $1) FROM x")
        .bind(&["4"])
        .parameter_types(&[23])
        .returns(&["4"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2346.
#[test]
fn should_type_a_parameter_inside_an_array_constructor() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, f NUMERIC[])",
        "INSERT INTO t VALUES (1, NULL)",
    ]);
    let script = [
        sql("UPDATE t SET f = ARRAY[1.5, $1]")
            .bind(&["2.25"])
            .parameter_types(&[1700])
            .completes("UPDATE 1"),
        sql("SELECT f FROM t").returns(&["{1.5,2.25}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2378.
#[test]
fn should_refuse_a_list_of_text_parameters_for_a_number_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (k INT PRIMARY KEY)",
        "INSERT INTO k VALUES (1), (2), (3)",
    ]);
    let script = [
        sql("PREPARE e (text, text) AS DELETE FROM k WHERE k = ANY(ARRAY[$1, $2])").fails("42883"),
        sql("DELETE FROM k WHERE k = ANY(ARRAY[$1, $2])")
            .declare(&[25, 25])
            .bind(&["1", "2"])
            .fails("42883"),
        sql("DELETE FROM k WHERE k = ANY($1)")
            .declare(&[1009])
            .bind(&["{1,2}"])
            .fails("42883"),
        sql("SELECT count(*) FROM k").returns(&["3"]),
        sql("DELETE FROM k WHERE k = ANY($1)")
            .bind(&["{1,2}"])
            .parameter_types(&[1007])
            .completes("DELETE 2"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2422.
#[test]
fn should_type_a_parameter_in_case_from_a_computed_operand() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (ts TIMESTAMP, d DATE, big BIGINT)",
        "INSERT INTO s VALUES ('2026-01-02 03:04:05', '2026-01-02', 5000000000)",
    ]);
    let script = [
        sql(
            "SELECT CASE ts + interval '0' WHEN $1 THEN 1 WHEN $1 + interval '1 day' THEN 2 \
             END FROM s",
        )
        .bind(&["2026-01-02 03:04:05"])
        .parameter_types(&[1114])
        .returns(&["1"]),
        sql("SELECT CASE abs(big) WHEN $1 THEN 1 WHEN $1 + 1::smallint THEN 2 END FROM s")
            .bind(&["5000000000"])
            .parameter_types(&[20])
            .returns(&["1"]),
        sql("SELECT CASE d + 1 WHEN $1 THEN 1 WHEN $1 + 1 THEN 2 END FROM s")
            .bind(&["2026-01-03"])
            .parameter_types(&[1082])
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2470.
#[test]
fn should_type_a_parameter_from_the_function_that_takes_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (id INT PRIMARY KEY, i INT, t TEXT, ts TIMESTAMP, ta TEXT[])",
        "INSERT INTO u VALUES (1, 7, 'x', '2024-01-02 10:00', '{a,b}')",
    ]);
    let script = [
        sql("SELECT upper($1) FROM u")
            .bind(&["b"])
            .parameter_types(&[25])
            .returns(&["B"]),
        sql("SELECT greatest(i, $1) FROM u")
            .bind(&["9"])
            .parameter_types(&[23])
            .returns(&["9"]),
        sql("SELECT least(i, $1) FROM u")
            .bind(&["9"])
            .parameter_types(&[23])
            .returns(&["7"]),
        sql("SELECT nullif(i, $1) FROM u")
            .bind(&["9"])
            .parameter_types(&[23])
            .returns(&["7"]),
        sql("SELECT date_trunc($1, ts) FROM u")
            .bind(&["day"])
            .parameter_types(&[25])
            .returns(&["2024-01-02 00:00:00"]),
        sql("SELECT to_char(ts, $1) FROM u")
            .bind(&["YYYY"])
            .parameter_types(&[25])
            .returns(&["2024"]),
        sql("SELECT ts AT TIME ZONE $1 IS NOT NULL FROM u")
            .bind(&["UTC"])
            .parameter_types(&[25])
            .returns(&["t"]),
        sql("SELECT mod(i, $1) FROM u")
            .bind(&["4"])
            .parameter_types(&[23])
            .returns(&["3"]),
        sql("SELECT md5($1) FROM u")
            .bind(&["4"])
            .parameter_types(&[25])
            .returns(&["a87ff679a2f3e71d9181a67b7542122c"]),
        sql("SELECT abs($1) FROM u")
            .bind(&["-4"])
            .parameter_types(&[701])
            .returns(&["4"]),
        sql("SELECT make_interval(days => $1) FROM u")
            .bind(&["4"])
            .parameter_types(&[23])
            .returns(&["4 days"]),
        sql("SELECT to_date($1, 'YYYY') FROM u")
            .bind(&["2024"])
            .parameter_types(&[25])
            .returns(&["2024-01-01"]),
        sql("SELECT array_to_string(ta, $1) FROM u")
            .bind(&["-"])
            .parameter_types(&[25])
            .returns(&["a-b"]),
        sql("SELECT string_to_array($1, ',') FROM u")
            .bind(&["a,b"])
            .parameter_types(&[25])
            .returns(&["{a,b}"]),
        sql("SELECT make_date($1, $2, $3) FROM u")
            .bind(&["2024", "1", "2"])
            .parameter_types(&[23, 23, 23])
            .returns(&["2024-01-02"]),
        sql("SELECT make_interval(secs => $1) FROM u")
            .bind(&["1.5"])
            .parameter_types(&[701])
            .returns(&["00:00:01.5"]),
        sql("SELECT abs($1) FROM u")
            .declare(&[25])
            .bind(&["4"])
            .fails("42883"),
        sql("SELECT mod(i, $1) FROM u")
            .declare(&[25])
            .bind(&["4"])
            .fails("42883"),
        sql("SELECT make_date($1, 1, 2) FROM u")
            .declare(&[25])
            .bind(&["2024"])
            .fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2471.
#[test]
fn should_accept_binary_arrays_of_dates_or_times() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT PRIMARY KEY, d DATE[])",
        "INSERT INTO r VALUES (1, '{2024-01-02}')",
    ]);
    let script = [
        sql("SELECT id FROM r WHERE d = $1")
            .declare(&[1182])
            .bind_binary(&[&[
                0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x3a, 0x00, 0x00,
                0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x22, 0x3f,
            ]])
            .returns(&["1"]),
        sql("SELECT $1::date[]")
            .declare(&[1182])
            .bind_binary(&[&[
                0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x3a, 0x00, 0x00,
                0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x22, 0x3f,
            ]])
            .returns(&["{2024-01-02}"]),
        sql("SELECT $1::time[]")
            .declare(&[1183])
            .bind_binary(&[&[
                0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x3b, 0x00, 0x00,
                0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08,
                0x61, 0xc4, 0x68, 0x00,
            ]])
            .returns(&["{10:00:00}"]),
        sql("SELECT $1::timestamp[]")
            .declare(&[1115])
            .bind_binary(&[&[
                0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x5a, 0x00, 0x00,
                0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x02, 0xb0, 0xe9,
                0xf2, 0xc0, 0xa0, 0x00,
            ]])
            .returns(&[r#"{"2024-01-02 00:00:00"}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2486.
#[test]
fn should_accept_an_undeclared_parameter_in_the_source_of_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, n TEXT)",
        "INSERT INTO k VALUES (1, 'a')",
        "CREATE TABLE gi (id INT PRIMARY KEY)",
        "INSERT INTO gi VALUES (1)",
    ]);
    let script = [
        sql("UPDATE k SET n = a.f FROM (SELECT gi.id, $1 AS f FROM gi) a WHERE k.id = a.id")
            .bind(&["pp"])
            .parameter_types(&[25])
            .completes("UPDATE 1"),
        sql("SELECT n FROM k").returns(&["pp"]),
        sql("WITH src AS (SELECT id, $1 AS f FROM gi) UPDATE k SET n = src.f FROM src WHERE k.id = src.id")
            .bind(&["q"])
            .parameter_types(&[25])
            .completes("UPDATE 1"),
        sql("MERGE INTO k USING (VALUES ($1, $2)) AS v(a, b) ON k.id = v.a::int WHEN MATCHED THEN UPDATE SET n = v.b")
            .bind(&["1", "zz"])
            .parameter_types(&[25, 25])
            .completes("MERGE 1"),
        sql("DELETE FROM k USING (SELECT $1 AS f) s WHERE k.n = s.f")
            .bind(&["zz"])
            .parameter_types(&[25])
            .completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2513.
#[test]
fn should_accept_typed_parameters_in_a_from_function_of_a_write() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE q (id INT PRIMARY KEY, t TEXT)"]);
    let script = [
        sql("INSERT INTO q SELECT * FROM unnest($1::int[], $2::text[])")
            .bind(&["{1}", "{a}"])
            .completes("INSERT 0 1"),
        sql("INSERT INTO q SELECT u.a, u.b FROM unnest($1::int[], $2::text[]) AS u(a, b)")
            .bind(&["{2}", "{b}"])
            .completes("INSERT 0 1"),
        sql(
            "UPDATE q SET t = u.b FROM unnest($1::int[], $2::text[]) AS u(a, b) WHERE q.id = \
             u.a",
        )
        .bind(&["{2}", "{c}"])
        .completes("UPDATE 1"),
        sql("INSERT INTO q SELECT x.i, x.t FROM json_to_recordset($1::json) AS x(i int, t text)")
            .bind(&[r#"[{"i":3,"t":"d"}]"#])
            .completes("INSERT 0 1"),
        sql("INSERT INTO q SELECT (e->>'i')::int, 'x' FROM jsonb_array_elements($1::jsonb) e")
            .bind(&[r#"[{"i":4}]"#])
            .completes("INSERT 0 1"),
        sql("SELECT id, t FROM q ORDER BY id").returns(&["1|a", "2|c", "3|d", "4|x"]),
        sql("WITH src AS (SELECT * FROM unnest($1::int[]) AS u(i)) DELETE FROM q USING src WHERE q.id = src.i")
            .bind(&["{2}"])
            .parameter_types(&[1007])
            .completes("DELETE 1"),
        sql("MERGE INTO q USING unnest($1::int[]) AS u(i) ON q.id = u.i WHEN MATCHED THEN DELETE")
            .bind(&["{1}"])
            .parameter_types(&[1007])
            .completes("MERGE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2514.
#[test]
fn should_type_a_parameter_beside_an_information_schema_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, v TEXT)"]);
    let statement = sql(
        "SELECT column_name FROM information_schema.columns WHERE table_name = $1 ORDER BY \
         ordinal_position",
    )
    .bind(&["t"])
    .parameter_types(&[25])
    .returns(&["id", "v"]);
    let alias = sql("SELECT c.column_name FROM information_schema.columns c WHERE c.table_name = $1 AND c.ordinal_position = $2")
        .bind(&["t", "2"])
        .parameter_types(&[25, 23])
        .returns(&["v"]);

    // Act
    let differences = database.differences(&[statement, alias]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2557.
#[test]
fn should_accept_a_parameter_in_a_join_that_selects_a_quoted_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE p (id INT PRIMARY KEY, "Id" INT)"#,
        r#"CREATE TABLE "J" ("A" INT, "B" INT)"#,
        "INSERT INTO p VALUES (1, 1)",
        r#"INSERT INTO "J" VALUES (1, 1)"#,
    ]);
    let script = [
        sql(r#"SELECT q."Id" FROM p q JOIN p r ON r.id = q.id WHERE q.id = $1"#)
            .bind(&["1"])
            .returns(&["1"]),
        sql(r#"SELECT "J"."A" FROM "J" JOIN p ON p.id = "J"."B" WHERE "J"."A" = $1"#)
            .bind(&["1"])
            .returns(&["1"]),
        sql(r#"SELECT q."Id" FROM p q JOIN p r ON r.id = q.id ORDER BY q.id LIMIT $1"#)
            .bind(&["1"])
            .returns(&["1"]),
        sql("PREPARE z(int) AS SELECT q.\"Id\" FROM p q JOIN p r ON r.id = q.id WHERE q.id = $1")
            .completes("PREPARE"),
        sql("EXECUTE z(1)").returns(&["1"]),
        sql(r#"UPDATE "J" SET "A" = r."Id" FROM p r WHERE r.id = "J"."B" AND r.id = $1"#)
            .bind(&["1"])
            .completes("UPDATE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2149.
#[test]
fn should_type_a_parameter_beside_a_volatile_call_in_a_write() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE x (id INT)", "INSERT INTO x VALUES (5)"]);
    let script = [
        sql("UPDATE x SET id = 1 WHERE random() <= $1")
            .bind(&["-1"])
            .parameter_types(&[701])
            .completes("UPDATE 0"),
        sql("SELECT id FROM x").returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2203.
#[test]
fn should_type_a_parameter_beside_a_column_of_a_quoted_schema() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE SCHEMA "Sch""#,
        r#"CREATE TABLE "Sch".tw (k INT PRIMARY KEY, v INT)"#,
        r#"INSERT INTO "Sch".tw VALUES (2, 5), (3, 6)"#,
    ]);
    let script = [
        sql(r#"SELECT v FROM "Sch".tw WHERE "Sch".tw.k = $1"#)
            .bind(&["2"])
            .parameter_types(&[23])
            .returns(&["5"]),
        sql(r#"UPDATE "Sch".tw SET v = 9 WHERE "Sch".tw.k = $1"#)
            .bind(&["2"])
            .parameter_types(&[23])
            .completes("UPDATE 1"),
        sql(r#"DELETE FROM "Sch".tw WHERE "Sch".tw.k = $1"#)
            .bind(&["3"])
            .parameter_types(&[23])
            .completes("DELETE 1"),
        sql(r#"SELECT k, v FROM "Sch".tw"#).returns(&["2|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2470.
#[test]
fn should_type_a_parameter_of_date_part_to_timestamp_as_well_as_having() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (id INT PRIMARY KEY, n INT, ts TIMESTAMP)",
        "INSERT INTO u VALUES (1, 7, '2024-01-02 10:00')",
    ]);
    let script = [
        sql("SELECT date_part($1, ts) FROM u")
            .bind(&["year"])
            .parameter_types(&[25])
            .returns(&["2024"]),
        sql("SELECT to_timestamp($1) = TIMESTAMPTZ '1970-01-01 00:00:00+00' FROM u")
            .bind(&["0"])
            .parameter_types(&[701])
            .returns(&["t"]),
        sql("SELECT n, count(*) FROM u GROUP BY n HAVING count(id) > $1")
            .bind(&["0"])
            .parameter_types(&[20])
            .returns(&["7|1"]),
        sql("SELECT n, count(*) FROM u GROUP BY n HAVING sum(id) > $1")
            .bind(&["0"])
            .parameter_types(&[20])
            .returns(&["7|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2486.
#[test]
fn should_type_the_values_that_an_orm_writes_from_a_derived_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a VARCHAR, b INT, id SERIAL)",
        "CREATE TABLE pj (id INT PRIMARY KEY, t TEXT)",
        "INSERT INTO pj VALUES (1, 'a'), (2, 'b')",
    ]);
    let script = [
        sql("INSERT INTO t (a, b) SELECT p0::VARCHAR, p1::INTEGER FROM (VALUES ($1, $2, 0), ($3, $4, 1)) AS imp_sen(p0, p1, sen_counter) ORDER BY sen_counter RETURNING t.id").bind(&["x", "1", "y", "2"]).parameter_types(&[25, 25, 25, 25]).returns(&["1", "2"]),
        sql("SELECT a, b FROM t ORDER BY id").returns(&["x|1", "y|2"]),
        sql("UPDATE pj SET t = u.t FROM (VALUES ($1, $2), ($3, $4)) AS u(id, t) WHERE pj.id = u.id::int").bind(&["1", "p", "2", "q"]).parameter_types(&[25, 25, 25, 25]).completes("UPDATE 2"),
        sql("SELECT id, t FROM pj ORDER BY id").returns(&["1|p", "2|q"]),
        sql("SELECT p::int FROM (VALUES ($1, 0)) v(p, c)").bind(&["5"]).parameter_types(&[25]).returns(&["5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2486.
#[test]
fn should_type_a_values_column_of_only_parameters_as_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT p FROM (VALUES ($1), ($2)) v(p)")
            .bind(&["a", "b"])
            .parameter_types(&[25, 25])
            .returns(&["a", "b"]),
        sql("SELECT p FROM (VALUES ($1), (3)) v(p)")
            .bind(&["5"])
            .parameter_types(&[23])
            .returns(&["5", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2513.
#[test]
fn should_describe_the_cast_types_of_a_from_function_of_a_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY, t TEXT)",
        "INSERT INTO q VALUES (1, 'a')",
    ]);
    let script = [
        sql("INSERT INTO q SELECT * FROM unnest($1::int[], $2::text[]) AS u(i, t) ON CONFLICT (id) DO UPDATE SET t = excluded.t").bind(&["{1}", "{z}"]).parameter_types(&[1007, 1009]).completes("INSERT 0 1"),
        sql("INSERT INTO q SELECT x.i, x.t FROM jsonb_to_recordset($1::jsonb) AS x(i int, t text)").bind(&[r#"[{"i":2,"t":"r"}]"#]).parameter_types(&[3802]).completes("INSERT 0 1"),
        sql("UPDATE q SET t = u.b FROM unnest($1::int[], $2::text[]) AS u(a, b) WHERE q.id = u.a").bind(&["{2}", "{s}"]).parameter_types(&[1007, 1009]).completes("UPDATE 1"),
        sql("SELECT id, t FROM q ORDER BY id").returns(&["1|z", "2|s"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2557.
#[test]
fn should_accept_a_parameter_in_on_as_well_as_set_beside_a_quoted_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE p (id INT PRIMARY KEY, "Id" INT)"#,
        r#"CREATE TABLE "J" ("A" INT, "B" INT)"#,
        "INSERT INTO p VALUES (1, 1)",
        r#"INSERT INTO "J" VALUES (1, 1)"#,
    ]);
    let script = [
        sql(r#"SELECT q."Id" FROM p q JOIN p r ON r.id = q.id AND r.id = $1"#)
            .bind(&["1"])
            .returns(&["1"]),
        sql(r#"UPDATE "J" SET "A" = $1 FROM p r WHERE r.id = "J"."B""#)
            .bind(&["4"])
            .completes("UPDATE 1"),
        sql(r#"SELECT j."A" FROM "J" j JOIN p r ON r.id = j."B" WHERE j."A" = $1"#)
            .bind(&["4"])
            .returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
