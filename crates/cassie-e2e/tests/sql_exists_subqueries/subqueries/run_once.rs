//! A subquery that mentions the enclosing row reads its tables once for all
//! rows, and answers what the same question asked with a join does.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// 60 people, of whom every fourth has no visits, and 240 visits, some of
/// nobody and some without an amount.
fn people(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    for statement in [
        "CREATE TABLE person (id INTEGER NOT NULL, city INTEGER, code TEXT NOT NULL)",
        "CREATE TABLE visit (id INTEGER NOT NULL, person INTEGER, amount INTEGER, \
         state TEXT NOT NULL)",
        "CREATE TABLE note (visit INTEGER NOT NULL, body TEXT NOT NULL)",
        "INSERT INTO person SELECT n, NULLIF(n % 7, 0), 'p' || n FROM generate_series(1, 60) AS s(n)",
        "INSERT INTO visit SELECT n, CASE WHEN n % 4 = 0 THEN NULL ELSE n % 80 END, \
         NULLIF(n % 9, 0), CASE WHEN n % 3 = 0 THEN 'late' ELSE 'done' END \
         FROM generate_series(1, 240) AS s(n)",
        "INSERT INTO note SELECT n * 5, 'n' || n FROM generate_series(1, 48) AS s(n)",
    ] {
        fixture.execute(statement).unwrap();
    }
    fixture
}

fn sorted(fixture: &SqlFixture, query: &str) -> Vec<String> {
    let mut rows = fixture
        .rows(query)
        .iter()
        .map(|row| format!("{row:?}"))
        .collect::<Vec<_>>();
    rows.sort_unstable();
    rows
}

fn scans(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["read_paths"]["collection_scans"]
        .as_u64()
        .unwrap()
}

/// The pairs whose first query returns other rows than its second, or reads
/// more than `most_scans` tables whole.
fn failures(fixture: &SqlFixture, pairs: &[(&str, &str)], most_scans: u64) -> Vec<String> {
    pairs
        .iter()
        .filter_map(|(query, same_as)| {
            let before = scans(fixture);
            let rows = sorted(fixture, query);
            let scans = scans(fixture) - before;
            let expected = sorted(fixture, same_as);
            assert!(!expected.is_empty(), "compares nothing: {same_as}");
            (rows != expected || scans > most_scans)
                .then(|| format!("same rows: {}, {scans} scans: {query}", rows == expected))
        })
        .collect()
}

#[test]
fn should_read_the_tables_of_a_correlated_condition_once() {
    // Arrange
    let fixture = people("subquery_once_conditions");
    let pairs = [
        (
            "SELECT id FROM person p WHERE EXISTS (SELECT 1 FROM visit v WHERE v.person = p.id)",
            "SELECT DISTINCT p.id FROM person p JOIN visit v ON v.person = p.id",
        ),
        (
            "SELECT id FROM person p \
             WHERE NOT EXISTS (SELECT 1 FROM visit v WHERE v.person = p.id AND v.state = 'late')",
            "SELECT p.id FROM person p LEFT JOIN \
             (SELECT DISTINCT person FROM visit WHERE state = 'late') v ON v.person = p.id \
             WHERE v.person IS NULL",
        ),
        (
            "SELECT id FROM person p \
             WHERE EXISTS (SELECT 1 FROM visit v WHERE v.person = p.id AND v.amount > p.city)",
            "SELECT DISTINCT p.id FROM person p JOIN visit v \
             ON v.person = p.id AND v.amount > p.city",
        ),
        (
            "SELECT id FROM person p \
             WHERE p.city IN (SELECT v.amount FROM visit v WHERE v.person = p.id)",
            "SELECT DISTINCT p.id FROM person p JOIN visit v \
             ON v.person = p.id AND v.amount = p.city",
        ),
        (
            "SELECT id FROM person p \
             WHERE 9 < (SELECT sum(v.amount) FROM visit v WHERE v.person = p.id)",
            "SELECT p.id FROM person p JOIN visit v ON v.person = p.id \
             GROUP BY p.id HAVING sum(v.amount) > 9",
        ),
        (
            "SELECT id FROM person p WHERE EXISTS (SELECT 1 FROM visit v WHERE v.person = p.id \
             AND EXISTS (SELECT 1 FROM note n WHERE n.visit = v.id))",
            "SELECT DISTINCT p.id FROM person p JOIN visit v ON v.person = p.id \
             JOIN note n ON n.visit = v.id",
        ),
    ];

    // Act
    let failures = failures(&fixture, &pairs, 6);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_read_the_tables_of_a_correlated_value_once() {
    // Arrange
    let fixture = people("subquery_once_values");
    let pairs = [
        (
            "SELECT id, (SELECT count(*) FROM visit v WHERE v.person = p.id) FROM person p",
            "SELECT p.id, count(v.id) FROM person p LEFT JOIN visit v ON v.person = p.id \
             GROUP BY p.id",
        ),
        (
            "SELECT id, (SELECT sum(v.amount) FROM visit v WHERE v.person = p.id) FROM person p",
            "SELECT p.id, sum(v.amount) FROM person p LEFT JOIN visit v ON v.person = p.id \
             GROUP BY p.id",
        ),
        (
            "SELECT id, (SELECT v.id FROM visit v WHERE v.person = p.id \
             ORDER BY v.id DESC LIMIT 1) FROM person p",
            "SELECT p.id, max(v.id) FROM person p LEFT JOIN visit v ON v.person = p.id \
             GROUP BY p.id",
        ),
        (
            "SELECT id, (SELECT v.id FROM visit v WHERE v.person = p.id \
             ORDER BY v.id LIMIT 1 OFFSET 1) FROM person p",
            "SELECT p.id, v.id + 80 FROM person p LEFT JOIN visit v \
             ON v.person = p.id AND v.id <= 80",
        ),
        (
            "SELECT p.city, sum((SELECT count(*) FROM visit v WHERE v.person = p.id)) \
             FROM person p GROUP BY p.city",
            "SELECT p.city, sum(c.n) FROM person p JOIN (SELECT q.id, count(v.id) AS n \
             FROM person q LEFT JOIN visit v ON v.person = q.id GROUP BY q.id) c ON c.id = p.id \
             GROUP BY p.city",
        ),
    ];

    // Act
    let failures = failures(&fixture, &pairs, 6);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_read_the_tables_of_a_correlated_having_a_fixed_number_of_times() {
    // Arrange
    let fixture = people("subquery_once_having");
    let pairs = [
        (
            "SELECT id, (SELECT count(*) FROM visit v WHERE v.person = p.id \
             HAVING count(*) < 3) FROM person p",
            "SELECT p.id, CASE WHEN count(v.id) < 3 THEN count(v.id) END FROM person p \
             LEFT JOIN visit v ON v.person = p.id GROUP BY p.id",
        ),
        (
            "SELECT id FROM person p WHERE EXISTS (SELECT 1 FROM visit v \
             WHERE v.person = p.id HAVING count(*) = 0)",
            "SELECT p.id FROM person p LEFT JOIN visit v ON v.person = p.id \
             GROUP BY p.id HAVING count(v.id) = 0",
        ),
    ];

    // Act
    let failures = failures(&fixture, &pairs, 6);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_order_by_a_correlated_value_with_one_read_of_its_table() {
    // Arrange
    let fixture = people("subquery_once_order");
    let query = "SELECT id FROM person p \
                 ORDER BY (SELECT count(*) FROM visit v WHERE v.person = p.id), id";
    let same_as = "SELECT p.id FROM person p LEFT JOIN visit v ON v.person = p.id \
                   GROUP BY p.id ORDER BY count(v.id), p.id";
    let before = scans(&fixture);

    // Act
    let rows = fixture.rows(query);
    let scans = scans(&fixture) - before;

    // Assert
    assert_eq!(rows, fixture.rows(same_as));
    assert!(scans <= 3, "{scans} scans");
}

#[test]
fn should_change_rows_by_a_correlated_value_with_one_read_of_its_table() {
    // Arrange
    let fixture = people("subquery_once_writes");
    let before = scans(&fixture);

    // Act
    fixture
        .execute(
            "UPDATE person SET city = (SELECT count(*) FROM visit v WHERE v.person = person.id)",
        )
        .unwrap();
    fixture
        .execute(
            "DELETE FROM person \
             WHERE NOT EXISTS (SELECT 1 FROM visit v WHERE v.person = person.id)",
        )
        .unwrap();
    let scans = scans(&fixture) - before;

    // Assert
    assert_eq!(
        sorted(&fixture, "SELECT city, count(*) FROM person GROUP BY city"),
        sorted(
            &fixture,
            "SELECT 3, count(*) FROM generate_series(1, 45) AS s(n)"
        ),
    );
    assert!(scans <= 8, "{scans} scans");
}

#[test]
fn should_change_rows_by_joined_values_with_one_read_of_each_table() {
    // Arrange
    let fixture = people("subquery_once_joined_writes");
    let late = "SELECT min(v.id), count(*)::TEXT FROM visit v \
                WHERE v.person = person.id AND v.state = 'late'";
    let writes = [
        format!("UPDATE person SET (city, code) = ({late})"),
        "MERGE INTO person p USING (SELECT id FROM person WHERE id <= 30) s ON p.id = s.id \
         WHEN MATCHED AND EXISTS (SELECT 1 FROM visit v WHERE v.person = s.id) \
         THEN UPDATE SET code = (SELECT count(*)::TEXT FROM visit v WHERE v.person = p.id) \
         WHEN MATCHED THEN DELETE"
            .to_string(),
    ];
    let expected = sorted(
        &fixture,
        "SELECT p.id, min(l.id), CASE WHEN p.id <= 30 THEN '3' ELSE count(l.id)::TEXT END \
         FROM person p LEFT JOIN visit l ON l.person = p.id AND l.state = 'late' \
         WHERE p.id > 30 OR p.id % 4 <> 0 GROUP BY p.id",
    );
    let before = scans(&fixture);

    // Act
    for write in &writes {
        fixture.execute(write).unwrap();
    }
    let scans = scans(&fixture) - before;

    // Assert
    assert_eq!(
        sorted(&fixture, "SELECT id, city, code FROM person"),
        expected
    );
    assert!(scans <= 10, "{scans} scans");
}

#[test]
fn should_let_a_nested_subquery_mention_the_outermost_row() {
    // Arrange
    let fixture = people("subquery_once_nested");
    let pairs = [
        (
            "SELECT id FROM person p WHERE EXISTS (SELECT 1 FROM note n \
             WHERE EXISTS (SELECT 1 FROM visit v WHERE v.id = n.visit AND v.person = p.id))",
            "SELECT DISTINCT p.id FROM person p JOIN visit v ON v.person = p.id \
             JOIN note n ON n.visit = v.id",
        ),
        (
            "SELECT id, (SELECT count(*) + p.id FROM visit v WHERE v.person = p.id) FROM person p",
            "SELECT p.id, count(v.id) + p.id FROM person p LEFT JOIN visit v \
             ON v.person = p.id GROUP BY p.id",
        ),
    ];

    // Act
    let failures = failures(&fixture, &pairs, u64::MAX);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_compare_values_of_different_types_in_a_correlated_condition() {
    // Arrange
    let fixture = sql_fixture("subquery_once_types", &[]);
    for statement in [
        "CREATE TABLE l (id INTEGER NOT NULL, d DATE, v VARCHAR(5), f DOUBLE PRECISION)",
        "CREATE TABLE r (t TIMESTAMP, c CHAR(5), n NUMERIC(6, 2))",
        "INSERT INTO l VALUES (1, '2024-01-01', 'a ', 1.5), (2, '2024-01-02', 'b', 2.5), \
         (3, NULL, NULL, NULL)",
        "INSERT INTO r VALUES ('2024-01-01 00:00:00', 'a', 1.50), \
         ('2024-01-02 10:00:00', 'c', 9.00), (NULL, NULL, NULL)",
    ] {
        fixture.execute(statement).unwrap();
    }
    let one = "SELECT 1 AS id";
    let pairs = [
        (
            "SELECT id FROM l WHERE EXISTS (SELECT 1 FROM r WHERE r.t = l.d)",
            one,
        ),
        (
            "SELECT id FROM l WHERE EXISTS (SELECT 1 FROM r WHERE r.c = l.v)",
            one,
        ),
        (
            "SELECT id FROM l WHERE EXISTS (SELECT 1 FROM r WHERE r.n = l.f)",
            one,
        ),
        ("SELECT id FROM l WHERE l.v IN (SELECT r.c FROM r)", one),
    ];

    // Act
    let failures = failures(&fixture, &pairs, u64::MAX);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_ignore_the_blanks_of_a_char_column_in_a_write_with_an_alias() {
    // Arrange
    let fixture = sql_fixture("subquery_once_blanks", &[]);
    for statement in [
        "CREATE TABLE l (id INTEGER NOT NULL, v VARCHAR(5), n INTEGER)",
        "CREATE TABLE m (id INTEGER NOT NULL, v VARCHAR(5))",
        "CREATE TABLE r (c CHAR(5))",
        "INSERT INTO l VALUES (1, 'a ', 0), (2, 'b', 0), (3, 'c ', 0)",
        "INSERT INTO m VALUES (1, 'x'), (2, 'a '), (3, 'c ')",
        "INSERT INTO r VALUES ('a'), ('c')",
    ] {
        fixture.execute(statement).unwrap();
    }

    // Act
    let updated = sorted(
        &fixture,
        "UPDATE l AS a SET n = (SELECT count(*) FROM r WHERE r.c = a.v) \
         WHERE EXISTS (SELECT 1 FROM r WHERE r.c = a.v) RETURNING a.id, a.n",
    );
    let deleted = sorted(
        &fixture,
        "DELETE FROM l AS a USING m AS b \
         WHERE a.id = b.id AND EXISTS (SELECT 1 FROM r WHERE r.c = b.v) RETURNING a.id",
    );

    // Assert
    assert_eq!(updated, sorted(&fixture, "VALUES (1, 1), (3, 1)"));
    assert_eq!(deleted, sorted(&fixture, "VALUES (2), (3)"));
}

#[test]
fn should_add_up_a_subquery_column_of_a_derived_table() {
    // Arrange
    let fixture = people("subquery_once_derived");
    let total = "SELECT count(*) FROM visit v JOIN person p ON p.id = v.person";
    let pairs = [
        (
            "SELECT sum(x.n) FROM (SELECT (SELECT count(*) FROM visit v WHERE v.person = p.id) \
             AS n FROM person p) x",
            total,
        ),
        (
            "WITH w AS (SELECT id, person FROM visit) SELECT sum(x.n) FROM \
             (SELECT (SELECT count(*) FROM w WHERE w.person = p.id) AS n FROM person p) x",
            total,
        ),
    ];

    // Act
    let failures = failures(&fixture, &pairs, u64::MAX);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_fail_only_for_rows_that_reach_the_failing_subquery() {
    // Arrange
    let fixture = people("subquery_once_errors");
    let failing = "SELECT 1 / (v.person - 1) FROM visit v WHERE v.person = p.id LIMIT 1";
    let guarded = format!("SELECT count(*) FROM person p WHERE p.id > 1 AND ({failing}) = 1");
    let reached = format!("SELECT count(*) FROM person p WHERE ({failing}) = 1");

    // Act
    let rows = fixture.rows(&guarded);
    let error = fixture.execute(&reached).map(|_| ()).unwrap_err();

    // Assert
    assert_eq!(
        rows,
        fixture.rows("SELECT count(*) FROM person WHERE id = 2")
    );
    assert!(error.to_string().contains("division by zero"), "{error}");
}
