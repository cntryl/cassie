//! The old and the new row of `RETURNING WITH (OLD AS o, NEW AS n)` have the
//! types of their columns (#2440). The expected values are PostgreSQL 18.6's.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

fn started(label: &str, setup: &[&str]) -> SqlFixture {
    let mut fixture = sql_fixture(label, &[]);
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    for sql in setup {
        run(&fixture, sql);
    }
    fixture
}

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The rows of `sql` as text, or its error.
fn text(fixture: &SqlFixture, sql: &str) -> String {
    let result = match fixture.execute(sql) {
        Ok(result) => result,
        Err(error) => return format!("{}: {error}", error.sql_state()),
    };
    let rows = result.rows().iter().map(|row| match row.as_slice() {
        [Value::String(text)] => text.clone(),
        other => format!("{other:?}"),
    });
    rows.collect::<Vec<_>>().join(", ")
}

/// A type, an old and a new value, expressions over the column `{c}`, and what
/// they give for the old and for the new value.
struct Case {
    data_type: &'static str,
    values: [&'static str; 2],
    expressions: &'static [&'static str],
    expected: [&'static str; 2],
}

const fn case(
    data_type: &'static str,
    values: [&'static str; 2],
    expressions: &'static [&'static str],
    expected: [&'static str; 2],
) -> Case {
    Case {
        data_type,
        values,
        expressions,
        expected,
    }
}

const TYPES: [Case; 20] = [
    case(
        "NUMERIC(8,2)",
        ["1.50", "3.25"],
        &["{c}", "{c} + 1", "{c} > 2", "round({c})"],
        ["1.50|2.50|false|2", "3.25|4.25|true|3"],
    ),
    case(
        "NUMERIC",
        ["12345678901234567890.5", "-0.25"],
        &["{c} * 2"],
        ["24691357802469135781.0", "-0.50"],
    ),
    case(
        "NUMERIC",
        ["NULL", "2.5"],
        &["{c}", "{c} * 2"],
        ["~|~", "2.5|5.0"],
    ),
    case(
        "REAL",
        ["0.5", "1.25"],
        &["{c}", "{c} * 2"],
        ["0.5|1", "1.25|2.5"],
    ),
    case(
        "BIGINT",
        ["9007199254740993", "-1"],
        &["{c} + 1"],
        ["9007199254740994", "0"],
    ),
    case(
        "DATE",
        ["'2026-01-02'", "'2026-02-02'"],
        &["{c}", "{c} + 1", "{c} - '2026-01-01'", "{c} > '2026-01-15'"],
        [
            "2026-01-02|2026-01-03|1|false",
            "2026-02-02|2026-02-03|32|true",
        ],
    ),
    case(
        "DATE",
        ["'2026-01-02'", "NULL"],
        &["{c} + 1"],
        ["2026-01-03", "~"],
    ),
    case(
        "TIMESTAMP",
        ["'2026-01-02 03:04:05'", "'2026-02-02'"],
        &["{c} + interval '1 day'", "extract(hour FROM {c})"],
        ["2026-01-03 03:04:05|3", "2026-02-03 00:00:00|0"],
    ),
    case(
        "TIMESTAMPTZ",
        ["'2026-01-02 03:04:05+02'", "'2026-02-02 00:00:00+00'"],
        &["{c}", "{c} + interval '1 day'"],
        [
            "2026-01-02 01:04:05+00|2026-01-03 01:04:05+00",
            "2026-02-02 00:00:00+00|2026-02-03 00:00:00+00",
        ],
    ),
    case(
        "TIME",
        ["'01:02:03.5'", "'22:00:00'"],
        &["{c} + interval '1 hour'"],
        ["02:02:03.5", "23:00:00"],
    ),
    case(
        "INTERVAL",
        ["'90 minutes'", "'1 day'"],
        &["{c} * 2", "{c} + {c}"],
        ["03:00:00|03:00:00", "2 days|2 days"],
    ),
    case(
        "UUID",
        [
            "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
            "'00000000-0000-0000-0000-000000000001'",
        ],
        &["{c}", "{c} = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"],
        [
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11|true",
            "00000000-0000-0000-0000-000000000001|false",
        ],
    ),
    case(
        "INET",
        ["'10.0.0.1/24'", "'10.1.0.0/16'"],
        &["host({c})", "masklen({c})"],
        ["10.0.0.1|24", "10.1.0.0|16"],
    ),
    case(
        "BYTEA",
        ["'\\x00ff61'", "'\\x61'"],
        &["encode({c}, 'hex')"],
        ["00ff61", "61"],
    ),
    case("BIT(3)", ["'101'", "'000'"], &["~ {c}"], ["010", "111"]),
    case(
        "JSONB",
        ["'{\"k\": 3}'", "'{\"k\": 4.5}'"],
        &["{c} ->> 'k'", "({c} -> 'k')::numeric + 1"],
        ["3|4", "4.5|5.5"],
    ),
    case(
        "mood",
        ["'happy'", "'sad'"],
        &["{c}", "{c} > 'ok'", "{c} = 'happy'"],
        ["happy|true|true", "sad|false|false"],
    ),
    case(
        "amount",
        ["2.5", "4"],
        &["{c}", "{c} * 2"],
        ["2.50|5.00", "4.00|8.00"],
    ),
    case(
        "INT[]",
        ["'{1,2}'", "'{7}'"],
        &["{c}[1] + 1", "array_length({c}, 1)"],
        ["2|2", "8|1"],
    ),
    case(
        "NUMERIC[]",
        ["'{1.5,NULL}'", "'{2.5}'"],
        &["{c}[1] * 2", "{c}"],
        ["3.0|{1.5,NULL}", "5.0|{2.5}"],
    ),
];

/// Statements that change the row from the old to the new value `{v}`.
const CHANGES: [&str; 3] = [
    "UPDATE t SET c = {v}",
    "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET c = {v}",
    "MERGE INTO t USING s ON t.id = s.id + 1 WHEN NOT MATCHED BY SOURCE THEN UPDATE SET c = {v}",
];

const DELETES: [&str; 2] = [
    "DELETE FROM t",
    "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE",
];

/// The texts of `expressions` over the column `c` of `image`, `~` for NULL.
fn joined(expressions: &[&str], image: &str) -> String {
    let texts = expressions
        .iter()
        .map(|expression| {
            let expression = expression.replace("{c}", &format!("{image}.c"));
            format!("coalesce(({expression})::text, '~')")
        })
        .collect::<Vec<_>>();
    texts.join(", ")
}

#[test]
fn should_give_row_images_the_types_of_their_columns() {
    // Arrange
    let fixture = started(
        "row-image-types",
        &[
            "SET timezone = 'UTC'",
            "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
            "CREATE DOMAIN amount AS NUMERIC(10,2) CHECK (VALUE < 1000)",
            "CREATE TABLE s (id INT)",
            "INSERT INTO s VALUES (1)",
        ],
    );
    let mut wrong = Vec::new();

    // Act
    for case in TYPES {
        let [before, after] = case.values;
        let [old, new] = case.expected;
        let none = vec!["~"; case.expressions.len()].join("|");
        for sql in [
            "DROP TABLE IF EXISTS t".to_owned(),
            format!("CREATE TABLE t (id INT PRIMARY KEY, c {})", case.data_type),
        ] {
            run(&fixture, &sql);
        }
        let statements = CHANGES
            .map(|sql| (sql, new))
            .into_iter()
            .chain(DELETES.map(|sql| (sql, none.as_str())));
        for (statement, new) in statements {
            run(&fixture, "DELETE FROM t");
            run(&fixture, &format!("INSERT INTO t VALUES (1, {before})"));
            let sql = format!(
                "{} RETURNING WITH (OLD AS o, NEW AS n) \
                 concat_ws('|', {}) || ' -> ' || concat_ws('|', {})",
                statement.replace("{v}", after),
                joined(case.expressions, "o"),
                joined(case.expressions, "n"),
            );
            let found = text(&fixture, &sql);
            if found != format!("{old} -> {new}") {
                wrong.push(format!("{}, {statement}: {found}", case.data_type));
            }
        }
    }

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_calculate_the_difference_between_row_images() {
    // Arrange
    let fixture = started(
        "row-image-difference",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, n NUMERIC(8,2), d DATE)",
            "CREATE TABLE lg (id INT, diff NUMERIC, days INT, was DATE)",
            "CREATE TABLE s (id INT, n NUMERIC)",
            "INSERT INTO t VALUES (1, 1.50, '2026-01-02')",
            "INSERT INTO s VALUES (1, 7.5), (2, 0.5)",
        ],
    );
    let returning = "RETURNING WITH (OLD AS p, NEW AS q) \
         concat_ws(' ', q.id, coalesce((q.n - p.n)::text, '~'), coalesce((q.d - p.d)::text, '~'))";

    // Act
    let returned = [
        "UPDATE t SET n = 3.25, d = '2026-02-02'",
        "UPDATE t SET n = s.n * 2 FROM s WHERE s.id = t.id",
        "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET n = t.n - s.n \
         WHEN NOT MATCHED THEN INSERT (id, n) VALUES (s.id, s.n)",
    ]
    .map(|sql| text(&fixture, &format!("{sql} {returning}")));
    run(
        &fixture,
        "WITH r AS (UPDATE t SET n = 5, d = '2026-02-05' WHERE id = 1 \
         RETURNING WITH (OLD AS p, NEW AS q) q.id, q.n - p.n AS diff, q.d - p.d AS days, p.d + 1 AS was) \
         INSERT INTO lg SELECT * FROM r",
    );
    let stored = text(
        &fixture,
        "SELECT concat_ws(' ', id, diff, days, was) FROM lg",
    );

    // Assert
    assert_eq!(returned, ["1 1.75 31", "1 11.75 0", "1 -7.50 0, 2 ~ ~"]);
    assert_eq!(stored, "1 -2.50 3 2026-02-03");
}

#[test]
fn should_find_an_array_of_a_row_image_in_a_list() {
    // Arrange
    let fixture = started(
        "row-image-membership",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, a INT[], b TEXT[], k INT)",
            "INSERT INTO t VALUES (1, '{3,NULL}', '{x,y}', 1)",
            "CREATE TABLE lg (id INT, r TEXT)",
        ],
    );
    let conditions = [
        ("o.a IN (n.a)", "true"),
        ("o.a NOT IN (n.a)", "false"),
        ("o.b IN (n.b)", "true"),
        ("o.a IN (ARRAY[9], n.a)", "true"),
        ("o.a IN (NULL, n.a)", "true"),
        ("o.a IN (ARRAY[9])", "false"),
        ("o.a IN (ARRAY[9], NULL)", "~"),
    ];

    // Act
    let found = conditions.map(|(condition, _)| {
        let sql = format!(
            "UPDATE t SET k = k + 1 RETURNING WITH (OLD AS o, NEW AS n) \
             coalesce(({condition})::text, '~')"
        );
        (condition, text(&fixture, &sql))
    });
    run(
        &fixture,
        "WITH u AS (UPDATE t SET k = 8 RETURNING WITH (OLD AS o, NEW AS w) w.id, \
         CASE WHEN o.a IN (w.a) THEN 'same' ELSE 'changed' END AS c) \
         INSERT INTO lg SELECT id, c FROM u",
    );
    let logged = text(&fixture, "SELECT r FROM lg");

    // Assert
    let expected = conditions.map(|(condition, value)| (condition, value.to_owned()));
    assert_eq!(found, expected);
    assert_eq!(logged, "same");
}
