//! A column alias list names the declared columns in their order (#2113), and
//! each name reads the column at its position (#2107). The columns that the list
//! leaves out keep their names (#2485).

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const IDENTITY_SETUP: &[&str] = &[
    "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
    "INSERT INTO n1 VALUES (1, 7), (2, 8)",
    "CREATE TABLE i1 (id INT PRIMARY KEY, email TEXT)",
    "INSERT INTO i1 VALUES (7, 'ann')",
];

const REPEATED_SETUP: &[&str] = &[
    "CREATE TABLE p1 (k INT PRIMARY KEY, c INT)",
    "CREATE TABLE p2 (k INT PRIMARY KEY, c INT)",
    "CREATE TABLE p3 (k INT PRIMARY KEY, c INT)",
    "INSERT INTO p1 VALUES (1, 2)",
    "INSERT INTO p2 VALUES (2, 3)",
    "INSERT INTO p3 VALUES (3, 4)",
];

/// Both tables have names that need quotes, and only `qi` declares an `id`.
const QUOTED_SETUP: &[&str] = &[
    r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT, "a.b" INT)"#,
    "INSERT INTO qc VALUES ('q', 1, 3, 2)",
    r#"CREATE TABLE qi (id INT PRIMARY KEY, "Num" INT)"#,
    "INSERT INTO qi VALUES (7, 1)",
];

/// Reads of the columns that a partial list leaves out, with their values.
const UNLISTED_READS: &[(&str, &[i64])] = &[
    (r#"SELECT p."Num" FROM qc p(c0)"#, &[1]),
    (r#"SELECT "Num", num, p."a.b" FROM qc p(c0)"#, &[1, 3, 2]),
    (
        r#"SELECT num FROM qc p(c0) WHERE p."Num" = 1 ORDER BY "Num""#,
        &[3],
    ),
    (
        r#"SELECT p."Num", count(*) FROM qc p(c0) GROUP BY p."Num""#,
        &[1, 1],
    ),
    (
        r#"SELECT q."Num", p.num FROM qc p("C", "D") JOIN qc q(c0) ON q."Num" = p."D""#,
        &[1, 3],
    ),
    (
        r#"SELECT p."Num", q.i FROM qc p(c0) JOIN qi q(i) ON p."Num" = q."Num""#,
        &[1, 7],
    ),
    (
        r#"SELECT s."Num", s."a.b" FROM (SELECT p.* FROM qc p(c0)) s"#,
        &[1, 2],
    ),
    (
        r#"SELECT t."Num" FROM (SELECT p.* FROM qc p(c0)) t(d0)"#,
        &[1],
    ),
    (
        r#"WITH s AS (SELECT * FROM qc p(c0)) SELECT s."Num" FROM s"#,
        &[1],
    ),
    (r#"SELECT (SELECT max(p."Num") FROM qc p(c0))"#, &[1]),
];

const THREE_KEYS: &str = "SELECT p1.k, p2.k, p3.k FROM p1 JOIN p2 ON p2.k = p1.c \
                          JOIN p3 ON p3.k = p2.c";

fn ints(values: &[i64]) -> Vec<Value> {
    values.iter().copied().map(Value::Int64).collect()
}

fn names(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    let result = fixture.execute(sql).expect(sql);
    result
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect()
}

#[test]
fn should_give_listed_names_to_the_declared_columns_of_a_table_without_id() {
    // Arrange
    let fixture = sql_fixture("issue-2113-declared", IDENTITY_SETUP);

    // Act
    let aliased = fixture.rows("SELECT a, b FROM n1 x(a, b) ORDER BY b");
    let cte = fixture.rows("WITH c(a, b) AS (SELECT * FROM n1) SELECT a, b FROM c ORDER BY b");
    let derived = fixture.rows("SELECT a, b FROM (SELECT * FROM n1) x(a, b) ORDER BY b");
    let filtered = fixture.rows("SELECT b FROM n1 x(a, b) WHERE a = 1");
    let reread = fixture.rows("WITH c AS (SELECT * FROM n1) SELECT a, b FROM c y(a, b) ORDER BY b");

    // Assert
    let both = vec![ints(&[1, 7]), ints(&[2, 8])];
    assert_eq!(aliased, both);
    assert_eq!(cte, both);
    assert_eq!(derived, both);
    assert_eq!(filtered, vec![ints(&[7])]);
    assert_eq!(reread, both);
}

#[test]
fn should_name_the_leading_declared_columns_given_a_short_list() {
    // Arrange
    let fixture = sql_fixture("issue-2113-short", IDENTITY_SETUP);

    // Act
    let aliased = fixture.rows("SELECT a, u FROM n1 x(a) ORDER BY u");
    let cte = fixture.rows("WITH c(a) AS (SELECT * FROM n1) SELECT a, u FROM c ORDER BY u");
    let derived = fixture.rows("SELECT a, u FROM (SELECT * FROM n1) x(a) ORDER BY u");
    let columns = names(&fixture, "SELECT * FROM n1 x(a)");

    // Assert
    let both = vec![ints(&[1, 7]), ints(&[2, 8])];
    assert_eq!(aliased, both);
    assert_eq!(cte, both);
    assert_eq!(derived, both);
    assert_eq!(columns, ["a", "u"]);
}

#[test]
fn should_read_the_quoted_columns_that_a_short_list_leaves_out() {
    // Arrange
    let fixture = sql_fixture("issue-2485-reads", QUOTED_SETUP);
    let expected = UNLISTED_READS
        .iter()
        .map(|(sql, values)| (*sql, vec![ints(values)]))
        .collect::<Vec<_>>();

    // Act
    let found = UNLISTED_READS
        .iter()
        .map(|(sql, _)| (*sql, fixture.rows(sql)))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_keep_the_quoted_names_that_a_short_list_leaves_out() {
    // Arrange
    let fixture = sql_fixture("issue-2485-names", QUOTED_SETUP);
    for statement in [
        "CREATE TABLE made AS SELECT p.* FROM qc p(c0)",
        "CREATE VIEW seen AS SELECT p.* FROM qc p(c0)",
    ] {
        fixture.execute(statement).expect(statement);
    }

    // Act
    let columns = names(&fixture, "SELECT * FROM qc p(c0)");
    let derived = names(&fixture, "SELECT s.* FROM (SELECT p.* FROM qc p(c0)) s");
    let stored = fixture.rows(r#"SELECT "Num", "a.b" FROM made"#);
    let viewed = fixture.rows(r#"SELECT "Num", "a.b" FROM seen"#);

    // Assert
    assert_eq!(columns, ["c0", "Num", "num", "a.b"]);
    assert_eq!(derived, ["c0", "Num", "num", "a.b"]);
    assert_eq!(stored, vec![ints(&[1, 2])]);
    assert_eq!(viewed, vec![ints(&[1, 2])]);
}

/// Refs #2779.
#[test]
fn should_keep_unbounded_bpchar_as_the_ctas_column_type() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2779-bpchar-ctas",
        &["CREATE TABLE t (b bpchar)", "INSERT INTO t VALUES ('abc')"],
    );

    // Act
    fixture
        .execute("CREATE TABLE c AS SELECT b FROM t")
        .expect("create table as keeps the selected type");
    let direct_column = fixture.rows("SELECT length(b), nullif(b, 'abc '::bpchar) FROM t");
    let source = fixture
        .execute("SELECT b FROM t")
        .expect("read source type");
    let copied = fixture
        .execute("SELECT b FROM c")
        .expect("read copied type");

    // Assert
    assert_eq!(source.columns()[0].type_oid, 1_042);
    assert_eq!(source.columns()[0].atttypmod, -1);
    assert_eq!(copied.columns()[0].type_oid, 1_042);
    assert_eq!(copied.columns()[0].atttypmod, -1);
    assert_eq!(direct_column, vec![vec![Value::Int64(3), Value::Null]]);
    assert_eq!(copied.rows(), &[vec![Value::String("abc".to_owned())]]);
}

#[test]
fn should_refuse_more_names_than_declared_columns() {
    // Arrange
    let fixture = sql_fixture("issue-2113-too-many", IDENTITY_SETUP);

    // Act
    let states = [
        "SELECT * FROM n1 x(a, b, c)",
        "SELECT * FROM (SELECT * FROM n1) x(a, b, c)",
        "WITH q(a, b, c) AS (SELECT * FROM n1) SELECT * FROM q",
        "WITH q AS (SELECT * FROM n1) SELECT * FROM q x(a, b, c)",
    ]
    .map(|sql| fixture.error(sql).descriptor().sql_state);

    // Assert
    assert_eq!(states, ["42P10"; 4]);
}

#[test]
fn should_keep_listed_values_through_joins_views_new_tables() {
    // Arrange
    let fixture = sql_fixture("issue-2113-join-view", IDENTITY_SETUP);
    fixture
        .execute("CREATE VIEW vx AS SELECT a, b FROM n1 x(a, b)")
        .expect("setup");
    fixture
        .execute("CREATE VIEW vy (a, b) AS SELECT * FROM n1")
        .expect("setup");
    fixture
        .execute("CREATE TABLE ct AS SELECT a, b FROM (SELECT * FROM n1) x(a, b)")
        .expect("setup");

    // Act
    let joined = fixture
        .rows("SELECT x.a, x.b, i.email FROM n1 x(a, b) JOIN i1 i ON i.id = x.b ORDER BY x.a");
    let derived =
        fixture.rows("SELECT x.a, i.email FROM i1 i JOIN (SELECT * FROM n1) x(a, b) ON i.id = x.b");
    let view = fixture.rows("SELECT a, b FROM vx ORDER BY a");
    let listed_view = fixture.rows("SELECT a, b FROM vy ORDER BY a");
    let table = fixture.rows("SELECT a, b FROM ct ORDER BY a");

    // Assert
    let both = vec![ints(&[1, 7]), ints(&[2, 8])];
    let ann = Value::String("ann".to_owned());
    assert_eq!(
        joined,
        vec![vec![Value::Int64(1), Value::Int64(7), ann.clone()]]
    );
    assert_eq!(derived, vec![vec![Value::Int64(1), ann]]);
    assert_eq!(view, both);
    assert_eq!(listed_view, both);
    assert_eq!(table, both);
}

#[test]
fn should_keep_listed_values_in_data_modification_sources() {
    // Arrange
    let fixture = sql_fixture("issue-2113-dml", IDENTITY_SETUP);

    // Act
    fixture.execute(
        "UPDATE i1 SET email = 'bea' FROM (SELECT * FROM n1) q(a, b) WHERE i1.id = q.b AND q.a = 1",
    ).expect("setup");
    let updated = fixture.rows("SELECT email FROM i1");
    fixture
        .execute("DELETE FROM i1 USING n1 x(a, b) WHERE i1.id = x.b AND x.a = 1")
        .expect("setup");
    let remaining = fixture.rows("SELECT id FROM i1");

    // Assert
    assert_eq!(updated, vec![vec![Value::String("bea".to_owned())]]);
    assert_eq!(remaining, Vec::<Vec<Value>>::new());
}

#[test]
fn should_give_each_repeated_derived_column_its_own_values() {
    // Arrange
    let fixture = sql_fixture("issue-2107-derived", REPEATED_SETUP);
    let source = format!("({THREE_KEYS}) q(a, b, c)");

    // Act
    let all = fixture.rows(&format!("SELECT a, b, c FROM {source}"));
    let star = fixture.rows(&format!("SELECT * FROM {source}"));
    let filtered = fixture.rows(&format!("SELECT a, b, c FROM {source} WHERE b = 2"));
    let grouped = fixture.rows(&format!(
        "SELECT b, c, count(*) FROM {source} GROUP BY b, c ORDER BY c"
    ));
    let summed = fixture.rows(&format!("SELECT sum(c), max(b) FROM {source}"));
    let joined = fixture.rows(&format!(
        "SELECT q.c, p.c FROM {source} JOIN p3 p ON p.k = q.c"
    ));
    let short = fixture.rows("SELECT a, k FROM (SELECT k, k FROM p1) q(a)");
    let starred =
        fixture.rows("SELECT b, d FROM (SELECT * FROM p1 JOIN p2 ON p2.k = p1.c) q(a, b, c, d)");
    let aliased_twice = fixture.rows("SELECT a, b FROM (SELECT k, c AS k FROM p1) q(a, b)");

    // Assert
    assert_eq!(all, vec![ints(&[1, 2, 3])]);
    assert_eq!(star, vec![ints(&[1, 2, 3])]);
    assert_eq!(filtered, vec![ints(&[1, 2, 3])]);
    assert_eq!(grouped, vec![ints(&[2, 3, 1])]);
    assert_eq!(summed, vec![ints(&[3, 2])]);
    assert_eq!(joined, vec![ints(&[3, 4])]);
    assert_eq!(short, vec![ints(&[1, 1])]);
    assert_eq!(starred, vec![ints(&[2, 3])]);
    assert_eq!(aliased_twice, vec![ints(&[1, 2])]);
}

#[test]
fn should_give_each_repeated_cte_column_its_own_values() {
    // Arrange
    let fixture = sql_fixture("issue-2107-cte", REPEATED_SETUP);

    // Act
    let listed = fixture.rows(&format!(
        "WITH q(a, b, c) AS ({THREE_KEYS}) SELECT a, b, c FROM q WHERE b = 2 ORDER BY c"
    ));
    let reread = fixture.rows(&format!(
        "WITH q AS ({THREE_KEYS}) SELECT a, b, c FROM q x(a, b, c) WHERE c = 3"
    ));

    // Assert
    assert_eq!(listed, vec![ints(&[1, 2, 3])]);
    assert_eq!(reread, vec![ints(&[1, 2, 3])]);
}

#[test]
fn should_keep_the_type_of_each_repeated_cte_column_under_an_alias_list() {
    // Arrange
    let fixture = sql_fixture("cte-repeated-types", &[]);

    // Act
    let rows = fixture.rows(
        "WITH q AS (SELECT 7 AS v, 'x'::text AS v, 9 AS v) \
         SELECT a + c, b FROM q x(a, b, c) WHERE c = 9",
    );

    // Assert
    assert_eq!(
        rows,
        vec![vec![Value::Int64(16), Value::String("x".into())]]
    );
}

#[test]
fn should_read_repeated_names_of_a_with_query_through_a_list() {
    // Arrange
    let fixture = sql_fixture("issue-2107-reread", REPEATED_SETUP);
    fixture
        .execute("INSERT INTO p1 VALUES (5, 6)")
        .expect("setup");

    // Act
    let short = fixture.rows("WITH w AS (SELECT k, k FROM p1) SELECT a FROM w q(a) ORDER BY a");
    let filtered =
        fixture.rows("WITH w AS (SELECT k, k FROM p1) SELECT a, b FROM w q(a, b) WHERE a = 5");
    let grouped = fixture
        .rows("WITH w AS (SELECT k, c AS k FROM p1) SELECT b, count(*) FROM w q(a, b) GROUP BY b ORDER BY b");
    let starred = fixture
        .rows("WITH w AS (SELECT * FROM p1 JOIN p2 ON p2.k = p1.c) SELECT * FROM w q(a, b, c, d)");
    let derived = fixture
        .rows("WITH w AS (SELECT k, c AS k FROM p1) SELECT a, b FROM (SELECT * FROM w) z(a, b) ORDER BY a");

    // Assert
    assert_eq!(short, vec![ints(&[1]), ints(&[5])]);
    assert_eq!(filtered, vec![ints(&[5, 5])]);
    assert_eq!(grouped, vec![ints(&[2, 1]), ints(&[6, 1])]);
    assert_eq!(starred, vec![ints(&[1, 2, 2, 3])]);
    assert_eq!(derived, vec![ints(&[1, 2]), ints(&[5, 6])]);
}

#[test]
fn should_keep_table_names_in_the_whole_row_given_a_column_list() {
    // Arrange
    let fixture = sql_fixture("issue-2113-whole-row", IDENTITY_SETUP);
    let row = "to_jsonb(x) ->> 'k', to_jsonb(x) ->> 'u'";
    let text = |value: &str| Value::String(value.to_owned());

    // Act
    let short = fixture.rows(&format!("SELECT {row} FROM n1 x(a) WHERE a = 1"));
    let full = fixture.rows(&format!("SELECT {row} FROM n1 x(a, b) WHERE b = 8"));

    // Assert
    assert_eq!(short, vec![vec![text("1"), text("7")]]);
    assert_eq!(full, vec![vec![text("2"), text("8")]]);
}

#[test]
fn should_keep_the_type_of_a_listed_id_beside_a_join() {
    // Arrange
    let fixture = sql_fixture("issue-2110-listed-id", IDENTITY_SETUP);

    // Act
    let joined = fixture.rows("SELECT id, email FROM n1 x(id, b) JOIN i1 o(n, email) ON o.n = x.b");
    let compared = fixture.rows("SELECT o.email FROM n1 x(id, b) JOIN i1 o(n, email) ON id = 1");

    // Assert
    assert_eq!(
        joined,
        vec![vec![Value::Int64(1), Value::String("ann".to_owned())]]
    );
    assert_eq!(compared, vec![vec![Value::String("ann".to_owned())]]);
}

#[test]
fn should_show_only_the_declared_columns_of_a_listed_with_query() {
    // Arrange
    let fixture = sql_fixture("issue-2113-listed-star", IDENTITY_SETUP);
    fixture
        .execute("CREATE TABLE n2 (k INT PRIMARY KEY, c INT)")
        .expect("setup");
    fixture
        .execute("INSERT INTO n2 VALUES (7, 3)")
        .expect("setup");
    let joined = "SELECT * FROM n1 p LEFT JOIN n2 q ON q.k = p.u";

    // Act
    let single = fixture.rows("WITH q(a, b) AS (SELECT * FROM n1) SELECT * FROM q ORDER BY a");
    let short = fixture.rows("WITH q(a) AS (SELECT * FROM n1) SELECT * FROM q ORDER BY a");
    let outer = fixture.rows(&format!(
        "WITH q(a, b, c, d) AS ({joined}) SELECT * FROM q ORDER BY a"
    ));
    let relisted = fixture.rows(&format!(
        "WITH w AS ({joined}) SELECT * FROM w q(a, b, c) ORDER BY a"
    ));

    // Assert
    let mut first = ints(&[1, 7, 7, 3]);
    let mut second = ints(&[2, 8]);
    second.extend([Value::Null, Value::Null]);
    assert_eq!(single, vec![ints(&[1, 7]), ints(&[2, 8])]);
    assert_eq!(short, vec![ints(&[1, 7]), ints(&[2, 8])]);
    assert_eq!(outer, vec![first.clone(), second.clone()]);
    assert_eq!(relisted, vec![std::mem::take(&mut first), second]);
}

#[test]
fn should_sort_by_the_position_of_a_repeated_output_name() {
    // Arrange
    let fixture = sql_fixture(
        "repeated-name-position",
        &[
            "CREATE TABLE s (id INT PRIMARY KEY, k INT, v INT)",
            "INSERT INTO s VALUES (1, 10, 3), (2, 20, 2), (3, 30, 1)",
        ],
    );
    let query = "SELECT k AS a, k AS a FROM s ORDER BY 2 DESC LIMIT 1";

    // Act
    let plain = fixture.rows(query);
    let listed = fixture.rows(&format!("SELECT x, y FROM ({query}) q(x, y)"));

    // Assert
    assert_eq!(plain, vec![ints(&[30, 30])]);
    assert_eq!(listed, vec![ints(&[30, 30])]);
}

#[test]
fn should_sort_a_listed_derived_table_by_its_repeated_output_name() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2113-sorted",
        &[
            "CREATE TABLE s (id INT PRIMARY KEY, k INT, v INT)",
            "INSERT INTO s VALUES (1, 10, 3), (2, 20, 2), (3, 30, 1)",
        ],
    );
    let sorted = |query: &str| fixture.rows(&format!("SELECT x, y FROM ({query}) q(x, y)"));

    // Act
    let renamed = sorted("SELECT k AS a, k AS a FROM s ORDER BY a DESC LIMIT 1");
    let over_a_column = sorted("SELECT v AS k, v AS k FROM s ORDER BY k LIMIT 1");
    let quoted = sorted(r#"SELECT k AS "A", k AS "A" FROM s ORDER BY "A" DESC LIMIT 1"#);
    let computed = sorted("SELECT k + 1 AS a, k + 1 AS a FROM s ORDER BY a DESC LIMIT 1");
    let distinct = sorted("SELECT DISTINCT k AS a, k AS a FROM s ORDER BY a DESC LIMIT 1");
    let second_page = sorted("SELECT k AS a, k AS a FROM s ORDER BY a DESC, v LIMIT 1 OFFSET 1");
    let lateral = fixture.rows(
        "SELECT q.x, q.y FROM s, LATERAL (SELECT t.k AS a, t.k AS a FROM s t WHERE t.k <> s.k \
         ORDER BY a DESC LIMIT 1) q(x, y) ORDER BY s.id",
    );
    let aggregated = fixture.rows(
        "SELECT string_agg(x::text, ',') FROM \
         (SELECT k AS a, k AS a FROM s ORDER BY a DESC) q(x, y)",
    );

    // Assert
    assert_eq!(renamed, vec![ints(&[30, 30])]);
    assert_eq!(over_a_column, vec![ints(&[1, 1])]);
    assert_eq!(quoted, vec![ints(&[30, 30])]);
    assert_eq!(computed, vec![ints(&[31, 31])]);
    assert_eq!(distinct, vec![ints(&[30, 30])]);
    assert_eq!(second_page, vec![ints(&[20, 20])]);
    assert_eq!(
        lateral,
        vec![ints(&[30, 30]), ints(&[30, 30]), ints(&[20, 20])]
    );
    assert_eq!(aggregated, vec![vec![Value::String("30,20,10".into())]]);
}
