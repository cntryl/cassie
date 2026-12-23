//! A key is the value that a query computes for the row.

use super::{ids, outcome, plan, run};
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};

const DUPLICATE: &str = "23505";

/// `expression` has the value `value` in the rows `first` and `equal`, and
/// another one in the row `other`.
struct Case {
    columns: &'static str,
    expression: &'static str,
    first: &'static str,
    equal: &'static str,
    other: &'static str,
    value: &'static str,
}

const fn case(
    columns: &'static str,
    expression: &'static str,
    rows: [&'static str; 3],
    value: &'static str,
) -> Case {
    let [first, equal, other] = rows;
    Case {
        columns,
        expression,
        first,
        equal,
        other,
        value,
    }
}

/// An expression over every type a column can have.
const TYPES: &[Case] = &[
    case("v SMALLINT", "abs(v)", ["-5", "5", "6"], "5"),
    case("v INT", "abs(v)", ["-5", "5", "6"], "5"),
    case("v BIGINT", "v * 2", ["5", "5", "6"], "10"),
    case("v REAL", "v * 2", ["1.5", "1.5", "2.5"], "3"),
    case(
        "v DOUBLE PRECISION",
        "abs(v)",
        ["-1.5", "1.5", "2.5"],
        "1.5",
    ),
    case("v NUMERIC", "abs(v)", ["-1.50", "1.5", "2"], "1.5"),
    case(
        "v NUMERIC(10, 2), w NUMERIC(10, 2)",
        "v * w",
        ["2, 3", "3, 2", "2, 2"],
        "6",
    ),
    case("v BOOLEAN", "NOT v", ["true", "true", "false"], "false"),
    case("v TEXT", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case("v VARCHAR(10)", "upper(v)", ["'Ab'", "'aB'", "'c'"], "'AB'"),
    case("v CHAR(4)", "lower(v)", ["'Ab'", "'aB'", "'c'"], "'ab'"),
    case(
        "v UUID",
        "v::text",
        [
            "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
            "'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
        ],
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
    ),
    case(
        "v BYTEA",
        "coalesce(v, v)",
        ["'\\xAB'", "'\\xab'", "'\\xcd'"],
        "'\\xab'::bytea",
    ),
    case(
        "v DATE",
        "v + 1",
        ["'2024-01-31'", "'2024-1-31'", "'2024-02-01'"],
        "DATE '2024-02-01'",
    ),
    case(
        "v TIME",
        "v::text",
        ["'10:00'", "'10:00:00'", "'11:00'"],
        "'10:00:00'",
    ),
    case(
        "v TIMETZ",
        "coalesce(v, v)",
        ["'10:00+00'", "'10:00:00+00'", "'11:00+00'"],
        "TIMETZ '10:00+00'",
    ),
    case(
        "v TIMESTAMP",
        "v::date",
        [
            "'2024-01-01 10:00'",
            "'2024-01-01 11:00'",
            "'2024-01-02 10:00'",
        ],
        "DATE '2024-01-01'",
    ),
    case(
        "v TIMESTAMPTZ, w TIMESTAMPTZ",
        "coalesce(v, w)",
        [
            "NULL, '2024-01-01 00:00+00'",
            "'2024-01-01 01:00+01', NULL",
            "'2024-01-02 00:00+00', NULL",
        ],
        "TIMESTAMPTZ '2024-01-01 00:00+00'",
    ),
    case(
        "v INTERVAL",
        "v * 2",
        ["'1 day'", "'24 hours'", "'2 days'"],
        "INTERVAL '2 days'",
    ),
    case(
        "v TEXT[]",
        "v[1]",
        ["ARRAY['x','a']", "ARRAY['x','b']", "ARRAY['y','a']"],
        "'x'",
    ),
    case(
        "v INT[]",
        "v[2]",
        ["ARRAY[1, 7]", "ARRAY[2, 7]", "ARRAY[1, 8]"],
        "7",
    ),
    case(
        "v NUMERIC[]",
        "v[1]",
        ["'{1.50}'", "'{1.5,2}'", "'{2}'"],
        "1.5",
    ),
    case(
        "v DATE[]",
        "v[1]",
        [
            "'{2024-01-01}'",
            "'{2024-01-01,2024-01-02}'",
            "'{2024-01-03}'",
        ],
        "DATE '2024-01-01'",
    ),
    case(
        "v JSON",
        "v ->> 'a'",
        [
            "'{\"a\":\"x\",\"b\":1}'",
            "'{\"a\":\"x\",\"b\":2}'",
            "'{\"a\":\"y\"}'",
        ],
        "'x'",
    ),
    case(
        "v JSONB",
        "v ->> 'a'",
        [
            "'{\"a\":\"x\",\"b\":1}'",
            "'{\"a\":\"x\",\"b\":2}'",
            "'{\"a\":\"y\"}'",
        ],
        "'x'",
    ),
    case(
        "v JSONB",
        "v -> 'a'",
        ["'{\"a\":1.0}'", "'{\"a\":1}'", "'{\"a\":2}'"],
        "'1'::jsonb",
    ),
    case(
        "v INET",
        "coalesce(v, v)",
        ["'10.0.0.1'", "'10.0.0.1/32'", "'10.0.0.2'"],
        "'10.0.0.1'::inet",
    ),
    case(
        "v MACADDR",
        "coalesce(v, v)",
        [
            "'08:00:2b:01:02:03'",
            "'08-00-2b-01-02-03'",
            "'08:00:2b:01:02:04'",
        ],
        "'08:00:2b:01:02:03'::macaddr",
    ),
    case(
        "v mood",
        "v::text",
        ["'happy'", "'happy'", "'sad'"],
        "'happy'",
    ),
    case("v amount", "abs(v)", ["-1.50", "1.5", "2"], "1.5"),
    case(
        "v pair",
        "v IS NULL",
        ["NULL", "NULL", "ROW(1, 'a')"],
        "true",
    ),
];

/// Every other kind of expression that an index accepts, over a type whose
/// values and stored text compare differently where there is one.
const KINDS: &[Case] = &[
    case("v TEXT", "v || '!'", ["'a'", "'a'", "'b'"], "'a!'"),
    case("v TEXT", "length(v)", ["'ab'", "'cd'", "'abc'"], "2"),
    case(
        "v TEXT",
        "substring(v, 1, 2)",
        ["'abc'", "'abd'", "'xyz'"],
        "'ab'",
    ),
    case("v TEXT", "trim(v)", ["' a'", "'a '", "'b'"], "'a'"),
    case(
        "v TEXT, w TEXT",
        "concat(v, w)",
        ["'a', 'bc'", "'ab', 'c'", "'x', 'y'"],
        "'abc'",
    ),
    case(
        "v TEXT",
        "coalesce(v, 'none')",
        ["NULL", "'none'", "'x'"],
        "'none'",
    ),
    case("v TEXT", "v LIKE 'a%'", ["'ab'", "'ac'", "'b'"], "true"),
    case("v TEXT", "v COLLATE \"C\"", ["'a'", "'a'", "'b'"], "'a'"),
    case("v INT", "v::text", ["7", "7", "8"], "'7'"),
    case(
        "v NUMERIC",
        "CASE WHEN v > 9 THEN 'big' ELSE 'small' END",
        ["10", "20", "2"],
        "'big'",
    ),
    case(
        "v NUMERIC",
        "CASE v WHEN 1.0 THEN 'one' ELSE 'more' END",
        ["1", "1.00", "2"],
        "'one'",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "v < w",
        ["9, 10", "9.5, 10", "10, 9"],
        "true",
    ),
    case(
        "v NUMERIC, w NUMERIC",
        "v > 5 AND w > 5",
        ["10, 10", "9, 20", "1, 1"],
        "true",
    ),
    case("v NUMERIC", "v BETWEEN 1 AND 5", ["10", "20", "2"], "false"),
    case("v NUMERIC", "v IN (1.0, 2)", ["1", "2", "3"], "true"),
    case(
        "v NUMERIC",
        "v IS DISTINCT FROM 1.0",
        ["1.00", "1", "2"],
        "false",
    ),
    case("v NUMERIC", "-v", ["1.50", "1.5", "2"], "-1.5"),
    case("v BOOLEAN", "v IS TRUE", ["true", "true", "false"], "true"),
    case(
        "v DATE",
        "v = '2024-1-31'",
        ["'2024-01-31'", "'2024-01-31'", "'2024-02-01'"],
        "true",
    ),
];

const TYPE_SETUP: &[&str] = &[
    "CREATE TYPE mood AS ENUM ('sad', 'happy')",
    "CREATE DOMAIN amount AS NUMERIC",
    "CREATE TYPE pair AS (a INT, b TEXT)",
];

/// What is wrong with `case`, read without an index, with one that is built
/// over the rows, and with one that the rows are added to.
fn mismatches(fixture: &SqlFixture, name: &str, case: &Case) -> Vec<String> {
    let Case {
        columns,
        expression,
        first,
        equal,
        other,
        value,
    } = case;
    let mut wrong = Vec::new();
    let mut expect = |step: &str, actual: String, expected: &str| {
        if actual != expected {
            wrong.push(format!("{columns}: {expression}: {step}: {actual}"));
        }
    };
    let matching = |table: &str| {
        let sql = format!("SELECT id FROM {table} WHERE ({expression}) = {value} ORDER BY id");
        match ids(fixture, &sql) {
            Ok(ids) => format!("{ids:?}"),
            Err(error) => error,
        }
    };
    for table in [format!("{name}_after"), format!("{name}_before")] {
        let sql = format!("CREATE TABLE {table} (id INT PRIMARY KEY, {columns})");
        expect("create table", outcome(fixture, &sql), "ok");
    }

    let table = format!("{name}_after");
    for (id, row) in [(1, first), (2, equal), (3, other)] {
        let sql = format!("INSERT INTO {table} VALUES ({id}, {row})");
        expect("insert without an index", outcome(fixture, &sql), "ok");
    }
    expect("scan", matching(&table), "[1, 2]");
    let sql = format!("CREATE UNIQUE INDEX {table}_u ON {table} (({expression}))");
    expect(
        "unique index over duplicates",
        outcome(fixture, &sql),
        DUPLICATE,
    );
    let sql = format!("CREATE INDEX {table}_i ON {table} (({expression}))");
    expect("index over rows", outcome(fixture, &sql), "ok");
    expect("indexed read", matching(&table), "[1, 2]");

    let table = format!("{name}_before");
    let sql = format!("CREATE UNIQUE INDEX {table}_u ON {table} (({expression}))");
    expect("unique index", outcome(fixture, &sql), "ok");
    for (id, row, expected) in [(1, first, "ok"), (3, other, "ok"), (2, equal, DUPLICATE)] {
        let sql = format!("INSERT INTO {table} VALUES ({id}, {row})");
        expect(
            &format!("insert row {id} into a unique index"),
            outcome(fixture, &sql),
            expected,
        );
    }
    expect("read of a unique index", matching(&table), "[1]");
    wrong
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_column_type() {
    // Arrange
    let fixture = sql_fixture("evaluated-index-types", TYPE_SETUP);

    // Act
    let wrong = TYPES
        .iter()
        .enumerate()
        .flat_map(|(position, case)| mismatches(&fixture, &format!("type_{position}"), case))
        .collect::<Vec<_>>();

    // Assert
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_kind_of_expression() {
    // Arrange
    let fixture = sql_fixture("evaluated-index-kinds", &[]);

    // Act
    let wrong = KINDS
        .iter()
        .enumerate()
        .flat_map(|(position, case)| mismatches(&fixture, &format!("kind_{position}"), case))
        .collect::<Vec<_>>();

    // Assert
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn should_refuse_an_equal_array_element_from_every_kind_of_write() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-writes",
        &[
            "CREATE TABLE ae (id INTEGER PRIMARY KEY, tags TEXT[])",
            "CREATE UNIQUE INDEX ae_u ON ae ((tags[1]))",
            "INSERT INTO ae VALUES (1, ARRAY['x','a']), (2, ARRAY['y','b'])",
        ],
    );
    let copy = CopyStatement {
        table: "ae".to_owned(),
        columns: Vec::new(),
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    let insert = outcome(&fixture, "INSERT INTO ae VALUES (3, ARRAY['x','b'])");
    let update = outcome(&fixture, "UPDATE ae SET tags = ARRAY['x'] WHERE id = 2");
    let upsert = outcome(
        &fixture,
        "INSERT INTO ae VALUES (2, ARRAY['z']) \
         ON CONFLICT (id) DO UPDATE SET tags = ARRAY['x','c']",
    );
    let copied = fixture
        .cassie
        .copy_from_csv_stdin(&fixture.session, &copy, b"4,\"{x,d}\"\n")
        .map_err(|error| error.sql_state());
    run(
        &fixture,
        &["BEGIN", "INSERT INTO ae VALUES (5, ARRAY['w'])"],
    );
    let staged = outcome(&fixture, "INSERT INTO ae VALUES (6, ARRAY['w','e'])");
    run(&fixture, &["ROLLBACK", "BEGIN"]);
    let stored = outcome(&fixture, "INSERT INTO ae VALUES (7, ARRAY['x','f'])");
    run(&fixture, &["ROLLBACK"]);

    // Assert
    assert_eq!(
        [insert, update, upsert, staged, stored],
        [DUPLICATE; 5].map(str::to_owned)
    );
    assert_eq!(copied, Err(DUPLICATE));
    assert_eq!(
        ids(&fixture, "SELECT id FROM ae ORDER BY id"),
        Ok(vec![1, 2])
    );
}

#[test]
fn should_find_the_existing_row_when_a_conflict_names_an_array_element() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-conflict",
        &[
            "CREATE TABLE ae (id INTEGER PRIMARY KEY, tags TEXT[], n INT)",
            "CREATE UNIQUE INDEX ae_u ON ae ((tags[1]))",
            "INSERT INTO ae VALUES (1, ARRAY['x','a'], 0)",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO ae VALUES (2, ARRAY['x','b'], 0) ON CONFLICT ((tags[1])) DO NOTHING",
            "INSERT INTO ae VALUES (3, ARRAY['x','c'], 5) \
             ON CONFLICT ((tags[1])) DO UPDATE SET n = EXCLUDED.n",
        ],
    );

    // Assert
    assert_eq!(ids(&fixture, "SELECT id FROM ae"), Ok(vec![1]));
    assert_eq!(ids(&fixture, "SELECT n FROM ae"), Ok(vec![5]));
}

#[test]
fn should_infer_an_index_whose_expression_or_condition_has_typed_operands() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-inference",
        &[
            "CREATE TABLE bills (id INT PRIMARY KEY, k INT, d DATE, paid NUMERIC, total NUMERIC)",
            "CREATE UNIQUE INDEX by_open ON bills (k) WHERE paid < total",
            "CREATE UNIQUE INDEX by_day ON bills (k) WHERE d >= '2024-1-31'",
            "CREATE UNIQUE INDEX by_sum ON bills ((paid + 1))",
            "INSERT INTO bills VALUES (1, 1, '2024-02-01', 9, 10)",
        ],
    );
    let targets = [
        "(k) WHERE paid < total",
        "(k) WHERE d >= '2024-01-31'",
        "((paid + 1))",
        "(k) WHERE paid > total",
    ];

    // Act
    let outcomes = targets.map(|target| {
        let sql = format!(
            "INSERT INTO bills VALUES (2, 1, '2024-02-02', 9.0, 10) ON CONFLICT {target} DO NOTHING"
        );
        outcome(&fixture, &sql)
    });

    // Assert
    assert_eq!(outcomes, ["ok", "ok", "ok", "42P10"].map(str::to_owned));
    assert_eq!(ids(&fixture, "SELECT id FROM bills"), Ok(vec![1]));
}

#[test]
fn should_find_every_row_with_an_array_element_through_its_index() {
    // Arrange
    let rows = (0..100)
        .map(|id| format!("({id}, ARRAY['t{}', 'z'], 0)", id % 50))
        .collect::<Vec<_>>();
    let fixture = sql_fixture(
        "evaluated-index-element-reads",
        &[
            "CREATE TABLE a1 (id INTEGER PRIMARY KEY, tags TEXT[], n INT)",
            &format!("INSERT INTO a1 VALUES {}", rows.join(", ")),
            "CREATE INDEX a1_i ON a1 ((tags[1]))",
        ],
    );

    // Act
    let selected = ids(
        &fixture,
        "SELECT id FROM a1 WHERE tags[1] = 't7' ORDER BY id",
    );
    run(&fixture, &["UPDATE a1 SET n = 1 WHERE tags[1] = 't7'"]);
    let updated = ids(&fixture, "SELECT id FROM a1 WHERE n = 1 ORDER BY id");
    run(&fixture, &["DELETE FROM a1 WHERE tags[1] = 't7'"]);
    let left = ids(&fixture, "SELECT count(*) FROM a1");

    // Assert
    assert_eq!(selected, Ok(vec![7, 57]));
    assert_eq!(updated, Ok(vec![7, 57]));
    assert_eq!(left, Ok(vec![98]));
}

#[test]
fn should_compare_amounts_as_numbers_in_the_condition_of_an_index() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-amounts",
        &[
            "CREATE TABLE bills (id INT PRIMARY KEY, k INT, paid NUMERIC, total NUMERIC)",
            "CREATE UNIQUE INDEX bills_u ON bills (k) WHERE paid < total",
            "INSERT INTO bills VALUES (1, 1, 9, 10)",
            "CREATE TABLE old_bills (id INT PRIMARY KEY, k INT, paid NUMERIC, total NUMERIC)",
            "INSERT INTO old_bills VALUES (1, 1, 9, 10), (2, 1, 9, 10), (3, 1, 10, 9)",
        ],
    );

    // Act
    let duplicate = outcome(&fixture, "INSERT INTO bills VALUES (2, 1, 9.5, 10)");
    let paid = outcome(&fixture, "INSERT INTO bills VALUES (3, 1, 10, 9)");
    let built = outcome(
        &fixture,
        "CREATE UNIQUE INDEX old_bills_u ON old_bills (k) WHERE paid < total",
    );
    let index = outcome(
        &fixture,
        "CREATE INDEX old_bills_i ON old_bills (k) WHERE paid < total",
    );

    // Assert
    assert_eq!(
        [duplicate, paid, built, index],
        [DUPLICATE, "ok", DUPLICATE, "ok"].map(str::to_owned)
    );
    let unpaid = "SELECT id FROM old_bills WHERE k = 1 AND paid < total ORDER BY id";
    assert_eq!(ids(&fixture, unpaid), Ok(vec![1, 2]));
}

#[test]
fn should_sort_by_an_expression_as_its_type_does() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-order",
        &[
            "CREATE TABLE o (id INT PRIMARY KEY, v NUMERIC, w NUMERIC)",
            "INSERT INTO o VALUES (1, 10, 1), (2, 9, 1), (3, -100, 1), (4, 2.5, 1)",
            "CREATE INDEX o_i ON o ((v * w))",
        ],
    );

    // Act
    let ordered = ids(&fixture, "SELECT id FROM o ORDER BY v * w LIMIT 3");
    let above = ids(&fixture, "SELECT id FROM o WHERE v * w > 5 ORDER BY id");

    // Assert
    assert_eq!(ordered, Ok(vec![3, 4, 2]));
    assert_eq!(above, Ok(vec![1, 2]));
}

#[test]
fn should_read_an_index_over_a_mixed_case_column() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-mixed-case",
        &[
            "CREATE TABLE mc (id INT PRIMARY KEY, \"Mail\" TEXT, mail TEXT, \"St\" TEXT)",
            "INSERT INTO mc VALUES (1, 'A@x', 'other', 'open'), (2, 'b@x', 'a@x', 'closed')",
            "CREATE INDEX mc_lower ON mc ((lower(\"Mail\")))",
            "CREATE INDEX mc_open ON mc (id) WHERE \"St\" = 'open'",
        ],
    );
    let by_mail = "SELECT id FROM mc WHERE lower(\"Mail\") = 'a@x'";
    let by_other = "SELECT id FROM mc WHERE lower(mail) = 'a@x'";
    let open = "SELECT id FROM mc WHERE id > 0 AND \"St\" = 'open'";

    // Act
    let plans = [by_mail, by_other, open].map(|sql| plan(&fixture, sql));

    // Assert
    assert!(plans[0].contains("mc_lower"), "{}", plans[0]);
    assert!(!plans[1].contains("mc_lower"), "{}", plans[1]);
    assert!(plans[2].contains("mc_open"), "{}", plans[2]);
    assert_eq!(ids(&fixture, by_mail), Ok(vec![1]));
    assert_eq!(ids(&fixture, by_other), Ok(vec![2]));
    assert_eq!(ids(&fixture, open), Ok(vec![1]));
}

#[test]
fn should_fail_a_write_whose_key_cannot_be_computed() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-failing-key",
        &[
            "CREATE TABLE f (id INT PRIMARY KEY, v NUMERIC)",
            "CREATE INDEX f_i ON f ((1 / v))",
            "INSERT INTO f VALUES (1, 2)",
        ],
    );

    // Act
    let failed = outcome(&fixture, "INSERT INTO f VALUES (2, 0)");

    // Assert
    assert_eq!(failed, "22012");
    assert_eq!(ids(&fixture, "SELECT id FROM f"), Ok(vec![1]));
}
