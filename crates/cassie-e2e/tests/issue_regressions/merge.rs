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
