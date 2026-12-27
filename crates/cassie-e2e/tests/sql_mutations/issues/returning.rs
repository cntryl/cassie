//! Open issues about returning: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2154.
#[test]
fn should_keep_an_upserts_own_changes_out_of_returning_subqueries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10), (2, 20), (5, 50)",
    ]);
    let statement = sql(
        "INSERT INTO held VALUES (1, 11), (2, 21) ON CONFLICT (id) DO UPDATE SET v = \
         excluded.v RETURNING id, (SELECT sum(v) FROM held) AS s",
    )
    .returns(&["1|80", "2|80"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2206.
#[test]
fn should_read_the_alias_of_an_insert_in_a_returning_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tw (k INT PRIMARY KEY, v INT)",
        "CREATE TABLE s (k INT, w INT)",
        "INSERT INTO s VALUES (8, 1), (8, 2), (9, 1)",
    ]);
    let statement = sql(
        "INSERT INTO tw AS i VALUES (8, 1) RETURNING k, (SELECT count(*) FROM s WHERE s.k = \
         i.k)",
    )
    .returns(&["8|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2206.
#[test]
fn should_read_a_quoted_insert_alias_in_a_returning_subquery() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE events ("Key" INT PRIMARY KEY)"#,
        "CREATE TABLE seen (k INT)",
        "INSERT INTO seen VALUES (1), (1), (2)",
    ]);
    let statement = sql(r#"INSERT INTO events AS "NewRow" VALUES (1), (2)
           RETURNING "Key", (SELECT count(*) FROM seen WHERE k = "NewRow"."Key")"#)
    .returns(&["1|2", "2|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2272.
#[test]
fn should_return_the_whole_row_of_a_source() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO n VALUES (1, 0)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("UPDATE n SET r = 1 FROM t WHERE n.id = t.id RETURNING t").returns(&["(1,3)"]),
        sql("DELETE FROM n USING t WHERE n.id = t.id RETURNING t").returns(&["(1,3)"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2325.
#[test]
fn should_return_the_columns_of_a_source_named_by_schema() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1)",
        "CREATE TABLE wide (id INT, a INT, b TEXT)",
        "INSERT INTO wide VALUES (1, 5, 'x')",
    ]);
    let statement =
        sql("UPDATE t SET n = 7 FROM public.wide WHERE t.id = wide.id RETURNING public.wide.*")
            .names(&["id", "a", "b"])
            .types(&[23, 23, 25])
            .returns(&["1|5|x"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2344.
#[test]
fn should_refuse_a_window_function_in_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("UPDATE t SET n = 1 RETURNING sum(n) OVER ()").fails("42P20"),
        sql("SELECT n FROM t").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2344.
#[test]
fn should_label_quoted_columns_in_returning_without_quotes() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TABLE "Cap" (id INT PRIMARY KEY, "Nn" INT)"#]);
    let statement = sql(r#"INSERT INTO "Cap" VALUES (1, 2) RETURNING "Cap".*"#)
        .names(&["id", "Nn"])
        .types(&[23, 23])
        .returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2365.
#[test]
fn should_name_a_quoted_target_table_inside_a_returning_expression() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Src" (id INT, n INT)"#,
        r#"INSERT INTO "Src" VALUES (1, 4)"#,
    ]);
    let script = [
        sql(r#"UPDATE "Src" SET n = 0 RETURNING "Src".n + 1"#).returns(&["1"]),
        sql(r#"DELETE FROM "Src" WHERE n = 0 RETURNING "Src".n + 1"#).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2368.
#[test]
fn should_use_a_whole_row_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT, n INT)",
        "INSERT INTO held VALUES (1, 1)",
    ]);
    let script = [
        sql("UPDATE held SET n = 4 RETURNING (held).*").returns(&["1|4"]),
        sql("UPDATE held SET n = 5 WHERE held = ROW(1, 4)").completes("UPDATE 1"),
        sql("SELECT n FROM held").returns(&["5"]),
        sql("UPDATE held AS h SET n = 6 WHERE h = ROW(1, 5) RETURNING (h).*").returns(&["1|6"]),
        sql("DELETE FROM held WHERE held = ROW(1, 6) RETURNING (held).*").returns(&["1|6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2440.
#[test]
fn should_calculate_with_the_old_or_new_values_of_decimal_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n NUMERIC(8,2), d DATE)",
        "CREATE TABLE lg (id INT, diff NUMERIC)",
        "INSERT INTO t VALUES (1, 1.50, '2026-01-02')",
    ]);
    let script = [
        sql(
            "UPDATE t SET n = 3.25 RETURNING WITH (OLD AS p, NEW AS q) p.n, p.n + 1, q.n - \
             p.n, p.n > 1",
        )
        .returns(&["1.50|2.50|1.75|t"]),
        sql(
            "UPDATE t SET d = '2026-02-02' RETURNING WITH (OLD AS p, NEW AS q) p.d + 1, q.d - \
             p.d",
        )
        .returns(&["2026-01-03|31"]),
        sql(
            "WITH r AS (UPDATE t SET n = 5 RETURNING WITH (OLD AS p, NEW AS q) q.id, q.n - p.n \
             AS diff) INSERT INTO lg SELECT * FROM r",
        )
        .completes("INSERT 0 1"),
        sql("SELECT * FROM lg").returns(&["1|1.75"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2154.
#[test]
fn should_keep_the_changes_of_other_writes_out_of_returning_subqueries() {
    // Arrange
    let setup = [
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10), (2, 20), (5, 50)",
    ];
    let writes = [
        "UPDATE held SET v = v + 1 WHERE id < 3 RETURNING id, (SELECT sum(v) FROM held)",
        "DELETE FROM held WHERE id < 3 RETURNING id, (SELECT sum(v) FROM held)",
        "MERGE INTO held USING (VALUES (1, 11), (2, 21)) s (id, v) ON held.id = s.id WHEN \
         MATCHED THEN UPDATE SET v = s.v RETURNING held.id, (SELECT sum(v) FROM held)",
    ];

    // Act
    let differences: String = writes
        .iter()
        .map(|write| Database::with(&setup).differences(&[sql(write).returns(&["1|80", "2|80"])]))
        .collect();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_return_the_old_as_well_as_new_rows_of_an_update() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, flag INT)",
        "INSERT INTO docs VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("UPDATE docs SET flag = 2 WHERE id = 1 RETURNING old.flag, new.flag").returns(&["0|2"]),
        sql("UPDATE docs SET flag = 3 WHERE id = 1 RETURNING old.*, new.*").returns(&["1|2|1|3"]),
        sql(
            "UPDATE docs SET flag = 4 WHERE id = 1 RETURNING WITH (OLD AS o, NEW AS n) o.*, \
             n.flag",
        )
        .returns(&["1|3|4"]),
        sql(
            "UPDATE docs SET flag = s.f FROM (VALUES (1, 11)) s (id, f) WHERE docs.id = s.id \
             RETURNING old.flag, new.flag, s.f",
        )
        .returns(&["4|11|11"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_return_a_null_new_row_from_a_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, flag INT)",
        "INSERT INTO docs VALUES (2, 0), (3, 0)",
    ]);
    let script = [
        sql("DELETE FROM docs WHERE id = 2 RETURNING old.id, new.id").returns(&["2|NULL"]),
        sql(
            "DELETE FROM docs USING (VALUES (3)) s (id) WHERE docs.id = s.id RETURNING old.id, \
             new.id, old.*",
        )
        .returns(&["3|NULL|3|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_return_the_old_as_well_as_new_rows_of_an_upsert_as_well_as_a_merge() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, flag INT)",
        "INSERT INTO docs VALUES (1, 4)",
    ]);
    let script = [
        sql(
            "INSERT INTO docs VALUES (1, 9) ON CONFLICT (id) DO UPDATE SET flag = excluded.flag \
             RETURNING old.flag, new.flag",
        )
        .returns(&["4|9"]),
        sql(
            "MERGE INTO docs USING (VALUES (1), (4)) s (id) ON docs.id = s.id WHEN MATCHED THEN \
             UPDATE SET flag = 12 WHEN NOT MATCHED THEN INSERT VALUES (s.id, 0) RETURNING WITH \
             (OLD AS o, NEW AS n) o.flag, n.flag, n.id",
        )
        .returns(&["9|12|1", "NULL|0|4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_keep_the_meaning_of_a_table_or_alias_called_old_or_new() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE old (id INT, n INT)",
        "INSERT INTO old VALUES (1, 1)",
        "CREATE TABLE plain (n INT)",
        "INSERT INTO plain VALUES (1)",
    ]);
    let script = [
        sql("UPDATE old SET n = 2 RETURNING old.n").returns(&["2"]),
        sql("UPDATE old AS new SET n = 3 RETURNING new.n").returns(&["3"]),
        sql("UPDATE plain AS old SET n = 2 RETURNING old.n, new.n").returns(&["2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2344.
#[test]
fn should_refuse_a_window_function_in_returning_of_every_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 3)",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (9, 0) RETURNING sum(n) OVER ()").fails("42P20"),
        sql("DELETE FROM t WHERE id = 1 RETURNING row_number() OVER ()").fails("42P20"),
        sql(
            "MERGE INTO t USING (VALUES (1)) s (id) ON t.id = s.id WHEN MATCHED THEN UPDATE SET \
             n = 0 RETURNING count(*) OVER ()",
        )
        .fails("42P20"),
        sql("SELECT id, n FROM t").returns(&["1|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2365.
#[test]
fn should_name_a_quoted_target_in_an_insert_as_well_as_as_a_whole_row() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TABLE "Src" (id INT, n INT)"#]);
    let script = [
        sql(r#"INSERT INTO "Src" VALUES (1, 4) RETURNING "Src".n + 1"#).returns(&["5"]),
        sql(r#"UPDATE "Src" SET n = 0 RETURNING "Src", "Src".n + 1"#).returns(&["(1,0)|1"]),
        sql(r#"DELETE FROM "Src" RETURNING "Src""#).returns(&["(1,0)"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2365.
#[test]
fn should_keep_apart_tables_whose_names_differ_only_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Tw" (id INT, n INT)"#,
        "CREATE TABLE tw (id INT, n INT)",
        r#"INSERT INTO "Tw" VALUES (1, 4)"#,
        "INSERT INTO tw VALUES (1, 40)",
    ]);
    let statement = sql(
        r#"UPDATE "Tw" SET n = "Tw".n + tw.n FROM tw WHERE "Tw".id = tw.id
           RETURNING "Tw".n + 1, tw.n + 1"#,
    )
    .returns(&["45|41"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2368.
#[test]
fn should_read_a_row_constructor_of_every_target_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, c INT)",
        "INSERT INTO t VALUES (1, 7)",
    ]);
    let script = [
        sql("UPDATE t SET c = length(ROW(t.*)::text) RETURNING *").returns(&["1|5"]),
        sql("UPDATE t SET c = 7").completes("UPDATE 1"),
        sql("UPDATE t SET c = 8 WHERE ROW(t.*) = ROW(1, 7)").completes("UPDATE 1"),
        sql("DELETE FROM t WHERE ROW(t.*) = ROW(1, 8) RETURNING ROW(t.*)::text")
            .returns(&["(1,8)"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_read_the_old_as_well_as_new_rows_in_returning_subqueries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, flag INT)",
        "INSERT INTO docs VALUES (1, 0), (2, 0), (3, 0)",
        "CREATE TABLE plain (n INT)",
        "INSERT INTO plain VALUES (1)",
    ]);
    let script = [
        sql("UPDATE plain SET n = 5 RETURNING (SELECT old.n + new.n)").returns(&["6"]),
        sql("INSERT INTO plain VALUES (7) RETURNING (SELECT new.n + 1), (SELECT old.n)")
            .returns(&["8|NULL"]),
        sql("DELETE FROM plain WHERE n = 7 RETURNING (SELECT max(id) FROM docs WHERE id < old.n)")
            .returns(&["3"]),
        sql(
            "WITH u AS (UPDATE docs SET flag = 7 WHERE id = 1 RETURNING old.flag AS was, \
             new.flag AS now) SELECT * FROM u",
        )
        .returns(&["0|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2187.
#[test]
fn should_refuse_a_row_image_name_that_the_write_uses_already() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE plain (n INT)", "INSERT INTO plain VALUES (1)"]);
    let script = [
        sql("UPDATE plain SET n = 2 RETURNING WITH (OLD AS o, NEW AS o) o.n").fails("42712"),
        sql("UPDATE plain SET n = 2 RETURNING WITH (OLD AS plain) plain.n").fails("42712"),
        sql("UPDATE plain SET n = 2 RETURNING WITH (OLD AS o) old.n").fails("42P01"),
        sql("UPDATE plain SET n = 2 WHERE old.n = 1").fails("42P01"),
        sql("UPDATE plain SET n = 3 FROM (VALUES (8)) old (z) RETURNING old.n").fails("42703"),
        sql("UPDATE plain SET n = 3 FROM (VALUES (8)) old (z) RETURNING old.z, new.n")
            .returns(&["8|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2666.
#[test]
fn should_resolve_pg_typeof_in_a_write_inside_with() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE q (id INT, v INT, t TEXT)"]);
    let script = [
        sql(
            "WITH w AS (INSERT INTO q VALUES (1, 2, 'a') RETURNING pg_typeof(id) AS t) \
             SELECT t, t::oid, t::text FROM w",
        )
        .returns(&["integer|23|integer"]),
        sql(
            "WITH w AS (UPDATE q SET t = pg_typeof(id)::text RETURNING pg_typeof(t), \
             upper(pg_typeof(v)::text), t) SELECT * FROM w",
        )
        .returns(&["text|INTEGER|integer"]),
        sql(
            "WITH w AS (MERGE INTO q USING (VALUES (1, 2.5)) s (i, n) ON q.id = s.i \
             WHEN MATCHED THEN UPDATE SET v = 3 RETURNING pg_typeof(s.n), pg_typeof(q.v)) \
             SELECT * FROM w",
        )
        .returns(&["numeric|integer"]),
        sql(
            "WITH w AS (DELETE FROM q WHERE pg_typeof(id)::text = 'integer' \
             RETURNING pg_typeof(old.t) AS t) SELECT t FROM w",
        )
        .returns(&["text"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
