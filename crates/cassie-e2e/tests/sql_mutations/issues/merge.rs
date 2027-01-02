//! Open issues about merge: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2162.
#[test]
fn should_reuse_a_key_that_the_same_merge_deletes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10)",
        "INSERT INTO src VALUES (1, 100)",
    ]);
    let script = [
        sql(
            "MERGE INTO held USING src ON src.id = held.id AND held.id > 5 WHEN NOT MATCHED \
             THEN INSERT (id, v) VALUES (src.id, src.v) WHEN NOT MATCHED BY SOURCE THEN DELETE",
        )
        .completes("MERGE 2"),
        sql("SELECT * FROM held").returns(&["1|100"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2273.
#[test]
fn should_list_the_source_columns_first_in_merge_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
        "CREATE TABLE t (tid INT PRIMARY KEY, a INT)",
        "INSERT INTO n VALUES (1, 0)",
        "INSERT INTO t VALUES (1, 7)",
    ]);
    let statement =
        sql("MERGE INTO n USING t ON n.id = t.tid WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *")
            .names(&["tid", "a", "id", "r"])
            .types(&[23, 23, 23, 23])
            .returns(&["1|7|1|5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2349.
#[test]
fn should_return_the_old_with_the_new_row_from_merge() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 10)",
        "INSERT INTO s VALUES (1, 20)",
    ]);
    let statement = sql(
        "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING \
         old.*, new.*",
    )
    .returns(&["1|10|1|20"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2349.
#[test]
fn should_use_the_usual_error_codes_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (a INT PRIMARY KEY, b INT)",
        "INSERT INTO f VALUES (1, 1)",
    ]);
    let script = [
        sql("INSERT INTO f (a, b) SELECT 1").fails("42601"),
        sql("INSERT INTO f (a) SELECT 1, 2").fails("42601"),
        sql("INSERT INTO f VALUES (1, 2) ON CONFLICT (a) DO UPDATE SET (a, b) = ROW(1, b + 1)")
            .fails("42702"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2437.
#[test]
fn should_refuse_a_merge_clause_that_can_never_apply() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE m (id INT PRIMARY KEY, v INT)",
        "INSERT INTO m VALUES (1, 1)",
    ]);
    let script = [
        sql(
            "MERGE INTO m USING (VALUES (1)) s(id) ON m.id = s.id WHEN MATCHED THEN UPDATE SET \
             v = 2 WHEN MATCHED THEN DELETE",
        )
        .fails("42601"),
        sql("MERGE INTO m USING (VALUES (1)) s(id) ON m.id = s.id WHEN NOT MATCHED THEN DO NOTHING WHEN NOT MATCHED AND s.id = 1 THEN INSERT (id, v) VALUES (s.id, 0)").fails("42601"),
        sql("MERGE INTO m USING (VALUES (1)) s(id) ON m.id = s.id WHEN NOT MATCHED BY SOURCE THEN DO NOTHING WHEN NOT MATCHED BY SOURCE THEN DELETE").fails("42601"),
        sql("SELECT v FROM m").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2162.
#[test]
fn should_keep_refusing_a_merge_that_leaves_a_duplicate_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v BIGINT)",
        "INSERT INTO held VALUES (1, 10), (2, 20)",
        "INSERT INTO src VALUES (2, 200)",
    ]);
    let script = [
        sql(
            "MERGE INTO held USING src ON false WHEN NOT MATCHED THEN INSERT (id, v) VALUES \
             (src.id, src.v) WHEN NOT MATCHED BY SOURCE AND held.id = 1 THEN DELETE",
        )
        .fails("23505"),
        sql("SELECT * FROM held ORDER BY id").returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2273.
#[test]
fn should_keep_the_order_of_named_stars_as_well_as_of_update_from() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
        "CREATE TABLE t (tid INT PRIMARY KEY, a INT)",
        "INSERT INTO n VALUES (1, 0)",
        "INSERT INTO t VALUES (1, 7)",
    ]);
    let script = [
        sql(
            "MERGE INTO n USING t ON n.id = t.tid WHEN MATCHED THEN UPDATE SET r = 5 RETURNING n.*",
        )
        .names(&["id", "r"])
        .returns(&["1|5"]),
        sql(
            "MERGE INTO n USING t ON n.id = t.tid WHEN MATCHED THEN UPDATE SET r = 6 RETURNING t.*",
        )
        .names(&["tid", "a"])
        .returns(&["1|7"]),
        sql("UPDATE n SET r = 7 FROM t WHERE n.id = t.tid RETURNING *")
            .names(&["id", "r", "tid", "a"])
            .returns(&["1|7|1|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2349.
#[test]
fn should_call_a_name_ambiguous_two_queries_deep_in_a_row_assignment() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (c1 INT, c2 TEXT)",
        "INSERT INTO held VALUES (1, 'm')",
        "CREATE TABLE src (x INT)",
        "INSERT INTO src VALUES (5)",
    ]);
    let script = [
        sql(
            "UPDATE held SET (c1, c2) = (SELECT (SELECT c1 FROM src q), 'n' FROM (SELECT x AS \
             c1 FROM src) z, (SELECT x AS c1 FROM src) w)",
        )
        .fails("42702"),
        sql("SELECT * FROM held").returns(&["1|m"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2437.
#[test]
fn should_keep_conditional_merge_clauses_as_well_as_clauses_of_other_kinds() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE m (id INT PRIMARY KEY, v INT)",
        "INSERT INTO m VALUES (1, 1), (3, 3)",
    ]);
    let script = [
        sql(
            "MERGE INTO m USING (VALUES (1), (2)) s (id) ON m.id = s.id \
             WHEN MATCHED AND false THEN UPDATE SET v = 3 \
             WHEN MATCHED THEN UPDATE SET v = 2 \
             WHEN NOT MATCHED AND false THEN INSERT (id, v) VALUES (s.id, 5) \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, 0) \
             WHEN NOT MATCHED BY SOURCE AND false THEN DELETE \
             WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = 4",
        )
        .completes("MERGE 3"),
        sql("SELECT id, v FROM m ORDER BY id").returns(&["1|2", "2|0", "3|4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2870.
#[test]
fn should_keep_an_explicit_null_of_a_merge_insert_into_a_json_column_with_a_default() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE t (id INT PRIMARY KEY, v JSONB DEFAULT '{"k":1}', n INT DEFAULT 7)"#,
        r#"CREATE TABLE needed (id INT PRIMARY KEY, v JSONB NOT NULL DEFAULT '{"k":1}')"#,
    ]);
    let script = [
        sql(
            "MERGE INTO t USING (SELECT 1 AS id, NULL::jsonb AS v) s ON t.id = s.id \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)",
        )
        .completes("MERGE 1"),
        sql("MERGE INTO t USING (SELECT 2 AS id) s ON t.id = s.id \
             WHEN NOT MATCHED THEN INSERT (id, v, n) VALUES (s.id, DEFAULT, NULL)")
        .completes("MERGE 1"),
        sql(
            "MERGE INTO t USING (SELECT 3 AS id, 'null'::jsonb AS v) s ON t.id = s.id \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)",
        )
        .completes("MERGE 1"),
        sql("SELECT id, v IS NULL, v ->> 'k', n FROM t ORDER BY id").returns(&[
            "1|t|NULL|7",
            "2|f|1|NULL",
            "3|f|NULL|7",
        ]),
        sql(
            "MERGE INTO needed USING (SELECT 1 AS id, NULL::jsonb AS v) s ON needed.id = s.id \
             WHEN NOT MATCHED THEN INSERT (id, v) VALUES (s.id, s.v)",
        )
        .fails("23502"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
