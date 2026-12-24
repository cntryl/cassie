//! A key is the value that a query computes for the row.

use super::cases::{Case, DOCUMENTS, ELEMENTS, KINDS, OPERATORS, TYPES};
use super::{ids, outcome, plan, run};
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};

const DUPLICATE: &str = "23505";

const SETUP: &[&str] = &[
    "CREATE EXTENSION IF NOT EXISTS vector",
    "CREATE TYPE mood AS ENUM ('sad', 'happy')",
    "CREATE DOMAIN amount AS NUMERIC",
    "CREATE DOMAIN due AS DATE",
    "CREATE DOMAIN labels AS TEXT[]",
    "CREATE TYPE pair AS (a INT, b TEXT)",
];

/// Compares every use of an index over the expression of one case with the
/// value that a query without an index computes.
struct Comparison<'a> {
    fixture: &'a SqlFixture,
    case: &'a Case,
    wrong: Vec<String>,
}

impl Comparison<'_> {
    fn expect(&mut self, step: &str, actual: &str, expected: &str) {
        if actual != expected {
            let Case {
                columns,
                expression,
                ..
            } = self.case;
            let wrong = format!("{columns}: {expression}: {step}: {actual}, not {expected}");
            self.wrong.push(wrong);
        }
    }

    fn run(&mut self, step: &str, sql: &str, expected: &str) {
        let actual = outcome(self.fixture, sql);
        self.expect(step, &actual, expected);
    }

    fn condition(&self) -> String {
        format!("({}) = {}", self.case.expression, self.case.value)
    }

    fn finds(&mut self, step: &str, table: &str, expected: &[i64]) {
        let sql = format!(
            "SELECT id FROM {table} WHERE {} ORDER BY id",
            self.condition()
        );
        let actual =
            ids(self.fixture, &sql).map_or_else(|error| error, |found| format!("{found:?}"));
        self.expect(step, &actual, &format!("{expected:?}"));
    }

    /// An index that is built over rows that exist.
    fn index_over_rows(&mut self, table: &str) {
        let Case {
            columns,
            expression,
            first,
            equal,
            other,
            ..
        } = self.case;
        let sql = format!("CREATE TABLE {table} (id INT PRIMARY KEY, {columns})");
        self.run("create a table", &sql, "ok");
        for (id, row) in [(1, first), (2, equal), (3, other)] {
            let sql = format!("INSERT INTO {table} VALUES ({id}, {row})");
            self.run("insert without an index", &sql, "ok");
        }
        self.finds("scan", table, &[1, 2]);
        let sql = format!("CREATE UNIQUE INDEX {table}_u ON {table} (({expression}))");
        self.run("unique index over duplicates", &sql, DUPLICATE);
        let sql = format!("CREATE INDEX {table}_i ON {table} (({expression}))");
        self.run("index over rows", &sql, "ok");
        self.finds("indexed read", table, &[1, 2]);
    }

    /// A unique index that rows are added to, removed from and changed in.
    fn unique_index(&mut self, table: &str) {
        let Case {
            columns,
            expression,
            first,
            equal,
            other,
            ..
        } = self.case;
        let sql = format!("CREATE TABLE {table} (id INT PRIMARY KEY, {columns})");
        self.run("create a table", &sql, "ok");
        let sql = format!("CREATE UNIQUE INDEX {table}_u ON {table} (({expression}))");
        self.run("unique index", &sql, "ok");
        let insert = |id, row| format!("INSERT INTO {table} VALUES ({id}, {row})");
        self.run("insert the first row", &insert(1, first), "ok");
        self.run("insert the other row", &insert(3, other), "ok");
        self.run("insert an equal row", &insert(2, equal), DUPLICATE);
        self.finds("read of a unique index", table, &[1]);
        let delete = format!("DELETE FROM {table} WHERE {}", self.condition());
        self.run("delete by the value", &delete, "ok");
        self.run("insert after the delete", &insert(2, equal), "ok");
        let values = match equal.split_once(", ") {
            Some((v, w)) if columns.contains(", w ") => format!("v = {v}, w = {w}"),
            _ => format!("v = {equal}"),
        };
        let update = format!("UPDATE {table} SET {values} WHERE id = 3");
        self.run("update to an equal value", &update, DUPLICATE);
        self.finds("read after the changes", table, &[2]);
    }

    /// A unique index whose condition is computed from the expression.
    fn partial_index(&mut self, table: &str) {
        let Case {
            columns,
            first,
            equal,
            other,
            ..
        } = self.case;
        let sql = format!("CREATE TABLE {table} (id INT PRIMARY KEY, k INT, {columns})");
        self.run("create a table", &sql, "ok");
        let condition = self.condition();
        let sql = format!("CREATE UNIQUE INDEX {table}_u ON {table} (k) WHERE {condition}");
        self.run("partial index", &sql, "ok");
        for (id, row, expected) in [(1, first, "ok"), (2, equal, DUPLICATE), (3, other, "ok")] {
            let sql = format!("INSERT INTO {table} VALUES ({id}, 1, {row})");
            self.run("insert beside a partial index", &sql, expected);
        }
        let sql = format!(
            "INSERT INTO {table} VALUES (4, 1, {equal}) \
             ON CONFLICT (k) WHERE {condition} DO NOTHING"
        );
        self.run("infer a partial index", &sql, "ok");
        self.finds("read beside a partial index", table, &[1]);
    }
}

/// What is wrong with the indexes over the expressions of `cases`.
fn mismatches(cases: &[Case]) -> String {
    let fixture = sql_fixture("evaluated-index-cases", SETUP);
    let mut wrong = Vec::new();
    for (position, case) in cases.iter().enumerate() {
        let mut comparison = Comparison {
            fixture: &fixture,
            case,
            wrong: Vec::new(),
        };
        comparison.index_over_rows(&format!("rows_{position}"));
        comparison.unique_index(&format!("unique_{position}"));
        comparison.partial_index(&format!("partial_{position}"));
        wrong.append(&mut comparison.wrong);
    }
    wrong.join("\n")
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_column_type() {
    // Arrange
    let cases = TYPES;

    // Act
    let wrong = mismatches(cases);

    // Assert
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_array_element() {
    // Arrange
    let cases = ELEMENTS;

    // Act
    let wrong = mismatches(cases);

    // Assert
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_kind_of_expression() {
    // Arrange
    let cases = KINDS;

    // Act
    let wrong = mismatches(cases);

    // Assert
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn should_hold_the_value_a_query_computes_for_every_operator() {
    // Arrange
    let cases = OPERATORS;

    // Act
    let wrong = mismatches(cases);

    // Assert
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn should_hold_the_value_a_query_computes_from_a_document() {
    // Arrange
    let cases = DOCUMENTS;

    // Act
    let wrong = mismatches(cases);

    // Assert
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn should_plan_a_read_of_the_index_over_an_expression() {
    // Arrange
    let fixture = sql_fixture("evaluated-index-plans", SETUP);
    let cases = [TYPES, ELEMENTS, KINDS, OPERATORS, DOCUMENTS];
    // A scan answers these.
    let scanned = [
        "v REAL: v * 2",
        "v JSONB: v -> 'a'",
        "v JSONB: v #> '{a,b}'",
        "v JSONB: v #- '{a}'",
        "v JSONB: v = '{\"a\":1}'",
        "v VECTOR(2): v <-> '[1,2]'",
        "v VECTOR(2): v <=> '[1,0]'",
        "v VECTOR(2): v <#> '[1,2]'",
    ];

    // Act
    let mut unused = Vec::new();
    for (position, case) in cases.into_iter().flatten().enumerate() {
        let Case {
            columns,
            expression,
            value,
            ..
        } = case;
        let table = format!("planned_{position}");
        let is_created = [
            format!("CREATE TABLE {table} (id INT PRIMARY KEY, {columns})"),
            format!("CREATE INDEX {table}_i ON {table} (({expression}))"),
        ]
        .iter()
        .all(|sql| outcome(&fixture, sql) == "ok");
        let sql = format!("SELECT id FROM {table} WHERE ({expression}) = {value}");
        let case = format!("{columns}: {expression}");
        if !is_created {
            unused.push(format!("{case}: no index"));
        } else if !scanned.contains(&case.as_str())
            && !plan(&fixture, &sql).contains(&format!("{table}_i"))
        {
            unused.push(case);
        }
    }

    // Assert
    assert!(unused.is_empty(), "{}", unused.join("\n"));
}

#[test]
fn should_leave_a_row_without_a_key_out_of_a_unique_index() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-null-keys",
        &[
            "CREATE TABLE n (id INT PRIMARY KEY, tags TEXT[], v NUMERIC, w NUMERIC)",
            "CREATE UNIQUE INDEX n_tag ON n ((tags[5]))",
            "CREATE UNIQUE INDEX n_product ON n ((v * w))",
        ],
    );

    // Act
    let inserted = outcome(
        &fixture,
        "INSERT INTO n VALUES (1, ARRAY['a'], NULL, 2), (2, ARRAY['a'], 1, NULL), (3, NULL, 2, 3)",
    );
    let without_tag = ids(
        &fixture,
        "SELECT id FROM n WHERE tags[5] IS NULL ORDER BY id",
    );
    let without_product = ids(&fixture, "SELECT id FROM n WHERE v * w IS NULL ORDER BY id");

    // Assert
    assert_eq!(inserted, "ok");
    assert_eq!(without_tag, Ok(vec![1, 2, 3]));
    assert_eq!(without_product, Ok(vec![1, 2]));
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
