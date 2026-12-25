//! A name in `ALTER COLUMN ... TYPE ... USING` means a column that the table had
//! before the statement. Any other name refuses the statement and changes
//! nothing (#2411). Values and codes are PostgreSQL 18.6's.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const UNDEFINED_COLUMN: &str = "42703";
const UNDEFINED_TABLE: &str = "42P01";

fn fixture(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TABLE other (id INT, c INT, z INT)",
            "INSERT INTO other VALUES (1, 77, 78)",
        ],
    );
    prepare(&fixture);
    fixture
}

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Makes the table `t` anew.
fn prepare(fixture: &SqlFixture) {
    for sql in [
        "DROP TABLE IF EXISTS t",
        "CREATE TABLE t (id INT PRIMARY KEY, c INT DEFAULT 7, d INT, num INT, \"Num\" INT)",
        "CREATE INDEX t_c ON t (c)",
        "INSERT INTO t VALUES (1, 10, 100, 5, 1000), (2, 20, 200, 6, 2000)",
    ] {
        run(fixture, sql);
    }
}

/// The rows, columns and indexes of the table `t`.
fn state(fixture: &SqlFixture) -> [Vec<Vec<Value>>; 3] {
    [
        "SELECT * FROM t ORDER BY id",
        "SELECT column_name, data_type, column_default FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 't' ORDER BY ordinal_position",
        "SELECT indexname, indexdef FROM pg_indexes WHERE tablename = 't' ORDER BY indexname",
    ]
    .map(|sql| fixture.rows(sql))
}

fn texts(values: &[&str]) -> Vec<Vec<Value>> {
    let text = |value: &&str| vec![Value::String((*value).to_owned())];
    values.iter().map(text).collect()
}

/// Runs each statement on a new table `t`. Returns those that are not refused
/// with the expected code, or that change the table.
fn not_refused(fixture: &SqlFixture, statements: &[(String, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    for (sql, code) in statements {
        prepare(fixture);
        let before = state(fixture);
        match fixture.execute(sql) {
            Ok(_) => found.push(format!("{sql}: accepted")),
            Err(error) if error.sql_state() != *code => found.push(format!("{sql}: {error}")),
            Err(_) => {}
        }
        if state(fixture) != before {
            found.push(format!("{sql}: changed the table"));
        }
    }
    found
}

const UNKNOWN: [(&str, &str); 25] = [
    ("nosuch::text", UNDEFINED_COLUMN),
    ("nosuch", UNDEFINED_COLUMN),
    ("t.nosuch::text", UNDEFINED_COLUMN),
    ("public.t.nosuch::text", UNDEFINED_COLUMN),
    ("\"C\"::text", UNDEFINED_COLUMN),
    ("\"NUM\"::text", UNDEFINED_COLUMN),
    ("t.\"NUM\"::text", UNDEFINED_COLUMN),
    ("upper(nosuch)", UNDEFINED_COLUMN),
    ("coalesce(nosuch::text, c::text)", UNDEFINED_COLUMN),
    (
        "CASE WHEN c > 10 THEN d ELSE nosuch END::text",
        UNDEFINED_COLUMN,
    ),
    (
        "CASE WHEN nosuch > 1 THEN 'a' ELSE 'b' END",
        UNDEFINED_COLUMN,
    ),
    ("ARRAY[c, nosuch]::text", UNDEFINED_COLUMN),
    ("nosuch[1]::text", UNDEFINED_COLUMN),
    ("(nosuch).f", UNDEFINED_COLUMN),
    ("nosuch ->> 'a'", UNDEFINED_COLUMN),
    ("nosuch COLLATE \"C\"", UNDEFINED_COLUMN),
    ("(c + nosuch)::text", UNDEFINED_COLUMN),
    ("(c IN (1, nosuch))::text", UNDEFINED_COLUMN),
    ("(nosuch IS NULL)::text", UNDEFINED_COLUMN),
    ("other.c::text", UNDEFINED_TABLE),
    ("other.nosuch::text", UNDEFINED_TABLE),
    ("public.other.c::text", UNDEFINED_TABLE),
    ("nowhere.c::text", UNDEFINED_TABLE),
    ("nowhere.t.c::text", UNDEFINED_TABLE),
    ("\"T\".c::text", UNDEFINED_TABLE),
];

#[test]
fn should_refuse_a_name_that_is_no_column_of_the_table() {
    // Arrange
    let fixture = fixture("using-names-unknown");
    let statements = UNKNOWN
        .iter()
        .map(|(using, code)| {
            let sql = format!("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {using}");
            (sql, *code)
        })
        .chain([(
            "ALTER TABLE t ALTER COLUMN c TYPE BIGINT USING other.c".to_owned(),
            UNDEFINED_TABLE,
        )])
        .collect::<Vec<_>>();

    // Act
    let found = not_refused(&fixture, &statements);

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

/// Ways to write the hidden identity of a row. `id` means it in a query on a
/// table without that column.
const IDENTITIES: [&str; 7] = [
    "id::text",
    "noid.id::text",
    "public.noid.id::text",
    "b || '-' || id",
    "coalesce(id::text, 'none')",
    "_id",
    "noid._id",
];

#[test]
fn should_refuse_the_hidden_identity_of_a_row() {
    // Arrange
    let fixture = fixture("using-names-identity");
    let tables = [
        vec!["CREATE TABLE noid (a INT, b TEXT)"],
        vec![
            "CREATE TABLE noid (id INT, b TEXT)",
            "ALTER TABLE noid RENAME COLUMN id TO a",
        ],
        vec![
            "CREATE TABLE noid (a INT, b TEXT, id INT)",
            "ALTER TABLE noid DROP COLUMN id",
        ],
    ];
    let rows = "SELECT a, b FROM noid ORDER BY a";
    let mut found = Vec::new();

    // Act
    for table in &tables {
        for sql in table {
            run(&fixture, sql);
        }
        run(
            &fixture,
            "INSERT INTO noid (a, b) VALUES (1, 'x'), (2, 'y')",
        );
        let before = fixture.rows(rows);
        for using in IDENTITIES {
            let sql = format!("ALTER TABLE noid ALTER COLUMN b TYPE TEXT USING {using}");
            let code = fixture.execute(&sql).err().map(|error| error.sql_state());
            let kept = fixture.rows(rows) == before;
            if code != Some(UNDEFINED_COLUMN) || !kept {
                found.push(format!("{table:?}, {using}: {code:?}, rows kept: {kept}"));
            }
        }
        run(&fixture, "DROP TABLE noid");
    }

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_refuse_the_hidden_identity_of_a_table_with_its_own_id() {
    // Arrange
    let fixture = fixture("using-names-own-id");

    // Act
    let refused = not_refused(
        &fixture,
        &[
            (
                "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING _id".to_owned(),
                UNDEFINED_COLUMN,
            ),
            (
                "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING t._id".to_owned(),
                UNDEFINED_COLUMN,
            ),
        ],
    );
    prepare(&fixture);
    run(
        &fixture,
        "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING id::text || t.id",
    );

    // Assert
    assert_eq!(refused, Vec::<String>::new());
    assert_eq!(
        fixture.rows("SELECT c FROM t ORDER BY id"),
        texts(&["11", "22"])
    );
}

#[test]
fn should_refuse_an_unknown_name_for_an_empty_table() {
    // Arrange
    let fixture = fixture("using-names-empty");
    run(&fixture, "DELETE FROM t");
    let before = state(&fixture);

    // Act
    let codes = ["nosuch::text", "t.nosuch::text", "other.c::text"].map(|using| {
        fixture
            .execute(&format!(
                "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {using}"
            ))
            .err()
            .map(|error| error.sql_state())
    });

    // Assert
    assert_eq!(
        codes,
        [UNDEFINED_COLUMN, UNDEFINED_COLUMN, UNDEFINED_TABLE].map(Some)
    );
    assert_eq!(state(&fixture), before);
}

#[test]
fn should_read_a_column_by_every_spelling_of_its_name() {
    // Arrange
    let mut fixture = sql_fixture("using-names-known", &[]);
    // Schemas are told apart only in a started database.
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    run(&fixture, "CREATE SCHEMA s2");
    let tables = [
        "DROP TABLE IF EXISTS s2.t",
        "CREATE TABLE s2.t (c INT, d INT)",
        "INSERT INTO s2.t VALUES (30, 300)",
        "DROP TABLE IF EXISTS \"T.x\"",
        "CREATE TABLE \"T.x\" (c INT, \"Num\" INT, \"a.b\" INT, \"q\"\"t\" INT, \"e\"\"\" INT)",
        "INSERT INTO \"T.x\" VALUES (40, 41, 42, 43, 44)",
    ];
    let cases = [
        ("t", "c", "10"),
        ("t", "C", "10"),
        ("t", "t.c", "10"),
        ("t", "T.C", "10"),
        ("t", "\"t\".c", "10"),
        ("t", "public.t.c", "10"),
        ("t", "postgres.public.t.c", "10"),
        ("public.t", "t.c", "10"),
        ("t", "num", "5"),
        ("t", "NUM", "5"),
        ("t", "\"Num\"", "1000"),
        ("t", "t.\"Num\"", "1000"),
        ("t", "t.d + c", "110"),
        ("s2.t", "c", "30"),
        ("s2.t", "t.d", "300"),
        ("s2.t", "s2.t.d", "300"),
        ("\"T.x\"", "\"T.x\".c", "40"),
        ("\"T.x\"", "public.\"T.x\".\"Num\"", "41"),
        ("public.\"T.x\"", "\"T.x\".\"a.b\"", "42"),
        ("\"T.x\"", "\"q\"\"t\"", "43"),
        ("\"T.x\"", "\"e\"\"\"", "44"),
    ];

    for (table, using, expected) in cases {
        prepare(&fixture);
        for sql in tables {
            run(&fixture, sql);
        }

        // Act
        run(
            &fixture,
            &format!("ALTER TABLE {table} ALTER COLUMN c TYPE TEXT USING ({using})::text"),
        );

        // Assert
        assert_eq!(
            fixture.rows(&format!("SELECT c FROM {table} ORDER BY c LIMIT 1")),
            texts(&[expected]),
            "{table}, USING {using}"
        );
    }
}

#[test]
fn should_refuse_a_name_that_the_statement_itself_adds() {
    // Arrange
    let fixture = fixture("using-names-added");
    let statements = [
        "ALTER TABLE t ADD COLUMN e INT DEFAULT 3, ALTER COLUMN c TYPE TEXT USING e::text",
        "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING e::text, ADD COLUMN e INT DEFAULT 3",
        "ALTER TABLE t ADD COLUMN e INT DEFAULT 3, ALTER COLUMN e TYPE TEXT USING e::text",
        "ALTER TABLE t ALTER COLUMN d TYPE BIGINT, ALTER COLUMN c TYPE TEXT USING nosuch::text",
        "ALTER TABLE t ALTER COLUMN c SET DEFAULT 4, ALTER COLUMN c TYPE TEXT USING nosuch",
        "ALTER TABLE t DROP COLUMN d, ALTER COLUMN c TYPE TEXT USING nosuch::text",
    ]
    .map(|sql| (sql.to_owned(), UNDEFINED_COLUMN));

    // Act
    let found = not_refused(&fixture, &statements);

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_read_the_values_of_a_column_that_the_statement_drops() {
    // Arrange
    let fixture = fixture("using-names-dropped");

    for sql in [
        "ALTER TABLE t DROP COLUMN d, ALTER COLUMN c TYPE TEXT USING d::text",
        "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING d::text, DROP COLUMN d",
        "ALTER TABLE t DROP COLUMN num, DROP COLUMN d, ALTER COLUMN c TYPE TEXT USING t.d::text",
        "ALTER TABLE t DROP COLUMN d, ADD COLUMN d INT DEFAULT 9, \
         ALTER COLUMN c TYPE TEXT USING d::text",
    ] {
        prepare(&fixture);

        // Act
        run(&fixture, sql);

        // Assert
        assert_eq!(
            fixture.rows("SELECT c FROM t ORDER BY id"),
            texts(&["100", "200"]),
            "{sql}"
        );
        let left = fixture.execute("SELECT d FROM t").is_ok();
        assert_eq!(left, sql.contains("ADD COLUMN d"), "{sql}");
    }
}

#[test]
fn should_read_a_column_that_an_earlier_statement_renamed_or_added() {
    // Arrange
    let fixture = fixture("using-names-transaction");
    let changes = [
        ("RENAME COLUMN d TO e", "e", "100"),
        ("ADD COLUMN e INT DEFAULT 4", "e", "4"),
    ];

    for (change, name, expected) in changes {
        // Act
        for sql in [
            "BEGIN".to_owned(),
            format!("ALTER TABLE t {change}"),
            format!("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {name}::text"),
        ] {
            run(&fixture, &sql);
        }
        let stored = fixture.rows("SELECT c FROM t ORDER BY id LIMIT 1");
        run(&fixture, "ROLLBACK");

        // Assert
        assert_eq!(stored, texts(&[expected]), "{change}, USING {name}");
    }
}

#[test]
fn should_refuse_a_column_that_an_earlier_statement_renamed_or_dropped() {
    // Arrange
    let fixture = fixture("using-names-transaction-refused");
    let changes = [
        ("RENAME COLUMN d TO e", "d"),
        ("RENAME COLUMN d TO e", "t.d"),
        ("DROP COLUMN d", "d"),
    ];

    for (change, name) in changes {
        // Act
        run(&fixture, "BEGIN");
        run(&fixture, &format!("ALTER TABLE t {change}"));
        let error = fixture.error(&format!(
            "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {name}::text"
        ));
        run(&fixture, "ROLLBACK");

        // Assert
        assert_eq!(error.sql_state(), UNDEFINED_COLUMN, "{change}: {error}");
    }
}

#[test]
fn should_name_a_renamed_table_by_its_new_name_only() {
    // Arrange
    let fixture = fixture("using-names-renamed-table");
    run(&fixture, "ALTER TABLE t RENAME TO u");

    // Act
    let old = fixture.error("ALTER TABLE u ALTER COLUMN c TYPE TEXT USING t.c::text");
    run(
        &fixture,
        "ALTER TABLE u ALTER COLUMN c TYPE TEXT USING u.c::text",
    );

    // Assert
    assert_eq!(old.sql_state(), UNDEFINED_TABLE, "{old}");
    assert_eq!(
        fixture.rows("SELECT c FROM u ORDER BY id"),
        texts(&["10", "20"])
    );
}

#[test]
fn should_still_refuse_an_expression_that_is_not_of_one_row() {
    // Arrange
    let fixture = fixture("using-names-other-rows");

    for using in [
        "(SELECT max(z) FROM other)::text",
        "(SELECT t.c)::text",
        "EXISTS (SELECT 1 FROM other WHERE other.c = t.c)::text",
        "sum(c)::text",
        "count(*)::text",
        "row_number() OVER ()::text",
        "generate_series(1, 2)::text",
    ] {
        let before = state(&fixture);

        // Act
        let altered = fixture.execute(&format!(
            "ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {using}"
        ));

        // Assert
        assert!(altered.is_err(), "{using}");
        assert_eq!(state(&fixture), before, "{using}");
    }
}

#[test]
fn should_refuse_an_unknown_name_over_rest() {
    // Arrange
    let fixture = fixture("using-names-rest");
    let before = state(&fixture);

    // Act
    let codes = ["nosuch::text", "other.c::text"].map(|using| {
        let sql = format!("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING {using}");
        let body = serde_json::json!({ "sql": sql }).to_string();
        cassie::rest::query::execute(&fixture.cassie, "root", body.as_bytes())
            .err()
            .map(|error| error.sql_state())
    });

    // Assert
    assert_eq!(codes, [UNDEFINED_COLUMN, UNDEFINED_TABLE].map(Some));
    assert_eq!(state(&fixture), before);
}
