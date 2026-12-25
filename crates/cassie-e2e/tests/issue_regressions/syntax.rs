//! Open issues about syntax: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2247.
#[test]
fn should_accept_a_parenthesized_table_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE h (id INT, v INT)",
        "INSERT INTO h VALUES (1, 2)",
    ]);
    let statement = sql("(TABLE h)").returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2275.
#[test]
fn should_accept_keywords_that_postgresql_reads_without_parentheses() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT current_schema").returns(&["public"]),
        sql("SELECT user IS NOT NULL").returns(&["t"]),
        sql("SELECT normalize('a', NFC)").returns(&["a"]),
        sql("SELECT normalize(concat('e', '\u{0301}'), NFC)").returns(&["é"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2382.
#[test]
fn should_accept_more_forms_of_keys() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE pi (a INT, b INT, PRIMARY KEY (a) INCLUDE (b))")
            .completes("CREATE TABLE"),
        sql("INSERT INTO pi VALUES (1, 1), (1, 2)").fails("23505"),
        sql("CREATE TABLE sr (a INT, b INT)").completes("CREATE TABLE"),
        sql("ALTER TABLE sr ADD UNIQUE (b), ADD FOREIGN KEY (a) REFERENCES sr (b)")
            .completes("ALTER TABLE"),
        sql("INSERT INTO sr VALUES (1, 2)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2382.
#[test]
fn should_change_a_table_whose_quoted_name_has_a_space() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TABLE "K old" (a INT)"#]);
    let script = [
        sql(r#"ALTER TABLE "K old" ADD COLUMN b INT"#).completes("ALTER TABLE"),
        sql(r#"INSERT INTO "K old" VALUES (1, 2)"#).completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2382.
#[test]
fn should_accept_more_forms_of_array_values() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ar (s TEXT[], b BIGINT)",
        "INSERT INTO ar (b) VALUES (7)",
    ]);
    let script = [
        sql("UPDATE ar SET s = ARRAY[b]").completes("UPDATE 1"),
        sql("SELECT s FROM ar").returns(&["{7}"]),
        sql("SELECT DISTINCT ON (c1) b, count(*) OVER () AS c1 FROM ar ORDER BY c1, b")
            .returns(&["7|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2402.
#[test]
fn should_accept_group_by_over_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (id INT, a INT)",
        "INSERT INTO f VALUES (1, 2), (1, 2)",
    ]);
    let statement = sql("SELECT * FROM f GROUP BY id, a").returns(&["1|2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2402.
#[test]
fn should_join_renamed_columns_with_using() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y INT)",
        "CREATE TABLE one (x INT)",
        "INSERT INTO g VALUES (1, 2)",
        "INSERT INTO one VALUES (2)",
    ]);
    let script = [
        sql("SELECT q.y, q.x FROM g q(y, x) JOIN one USING (x)").returns(&["1|2"]),
        sql("SELECT * FROM g q(y, x) JOIN one USING (x)")
            .names(&["x", "y"])
            .types(&[23, 23])
            .returns(&["2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2402.
#[test]
fn should_create_a_table_without_columns() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE z0 ()").completes("CREATE TABLE"),
        sql("ALTER TABLE z0 ADD COLUMN a INT").completes("ALTER TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_the_star_of_a_table_as_an_argument() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("SELECT count(t.*) FROM t").returns(&["2"]),
        sql("SELECT count(q.*) FROM t AS q").returns(&["2"]),
        sql("SELECT ROW(t.*)::text FROM t ORDER BY id").returns(&["(1,1)", "(2,2)"]),
        sql("SELECT to_jsonb(t.*) FROM t WHERE id = 1").returns(&[r#"{"n": 1, "id": 1}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_a_from_subquery_without_alias() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let statement = sql("SELECT count(*) FROM (SELECT id FROM t)").returns(&["2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_a_list_of_names_in_drop_index() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "CREATE INDEX i1 ON t (n)",
        "CREATE INDEX i2 ON t (n, id)",
    ]);
    let script = [
        sql("DROP INDEX i1, i2").completes("DROP INDEX"),
        sql("SELECT count(*) FROM pg_indexes WHERE indexname IN ('i1', 'i2')").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_nested_joins_without_parentheses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let statement = sql(
        "SELECT a.id, b.id, c.id FROM t a LEFT JOIN t b JOIN t c ON b.id = c.id ON a.id = c.id \
         + 1 ORDER BY 1",
    )
    .returns(&["1|NULL|NULL", "2|1|1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_a_variadic_array_argument() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT concat_ws('-', VARIADIC ARRAY['a','b'])").returns(&["a-b"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_accept_an_array_element_as_a_target_of_insert() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE j (id INT PRIMARY KEY, a INT[])"]);
    let script = [
        sql("INSERT INTO j (id, a[1]) VALUES (2, 4)").completes("INSERT 0 1"),
        sql("SELECT id, a FROM j").returns(&["2|{4}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_keep_an_array_insert_target_after_identity_removal() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE ai (id INT GENERATED ALWAYS AS IDENTITY, a INT[])"]);
    let script = [
        sql("INSERT INTO ai (id, a[1]) OVERRIDING USER VALUE VALUES (99, 4)")
            .completes("INSERT 0 1"),
        sql("SELECT a FROM ai").returns(&["{4}"]),
        sql("PREPARE pai(int, int) AS INSERT INTO ai (a[$1]) VALUES ($2)").completes("PREPARE"),
        sql("EXECUTE pai(1, 7)").completes("INSERT 0 1"),
        sql("SELECT a FROM ai ORDER BY id").returns(&["{4}", "{7}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_refuse_an_insert_array_slice_before_execution() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE ia (id INT PRIMARY KEY, a INT[])"]);
    let statement = sql("INSERT INTO ia (id, a[1:2]) VALUES (1, 4)").fails("0A000");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2574.
#[test]
fn should_keep_cross_joins_left_associative() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE ca (id INT)", "INSERT INTO ca VALUES (1), (2)"]);
    let statement =
        sql("SELECT count(*) FROM ca a CROSS JOIN ca b CROSS JOIN ca c").returns(&["8"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
