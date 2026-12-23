//! Scans and joins leave out columns the query does not read. Every place a query can
//! name a column must count as reading it.

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// `teams` (3 rows) and `people` (4 rows, one without a team). Each column is distinct, so
/// a dropped one changes the answer.
fn people_and_teams(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE teams (id BIGINT PRIMARY KEY, name TEXT, city TEXT, budget BIGINT)",
            "CREATE TABLE people (id BIGINT PRIMARY KEY, team_id BIGINT, name TEXT, age BIGINT, \"Pay\" BIGINT, doc JSONB)",
            "INSERT INTO teams VALUES (1, 'red', 'oslo', 100), (2, 'blue', 'rome', 200), (3, 'green', 'bern', 300)",
            "INSERT INTO people VALUES \
             (10, 1, 'ann', 40, 7, '{\"k\": \"a\"}'), (11, 1, 'bob', 30, 9, '{\"k\": \"b\"}'), \
             (12, 2, 'cat', 50, 8, '{\"k\": \"c\"}'), (13, NULL, 'dan', 20, 6, '{\"k\": \"d\"}')",
        ],
    )
}

/// The rows as `a|b` lines, with NULL as `-`.
fn lines(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    use cassie::types::Value;
    fixture
        .rows(sql)
        .iter()
        .map(|row| {
            let cells = row.iter().map(|value| match value {
                Value::Null => "-".to_owned(),
                Value::String(text) => text.clone(),
                Value::Int64(number) => number.to_string(),
                Value::Bool(flag) => flag.to_string(),
                other => format!("{other:?}"),
            });
            cells.collect::<Vec<_>>().join("|")
        })
        .collect()
}

type Case = (&'static str, &'static [&'static str]);

fn answers(fixture: &SqlFixture, cases: &[Case]) -> Vec<Vec<String>> {
    cases.iter().map(|(sql, _)| lines(fixture, sql)).collect()
}

fn assert_answers(cases: &[Case], answers: &[Vec<String>]) {
    assert_eq!(cases.len(), answers.len());
    for ((sql, expected), answer) in cases.iter().zip(answers) {
        assert_eq!(answer, expected, "{sql}");
    }
}

#[test]
fn should_read_columns_that_only_a_clause_of_a_scan_names() {
    // Arrange
    let fixture = people_and_teams("unread-columns-scan");
    let cases: &[Case] = &[
            ("SELECT name FROM people WHERE age > 35 ORDER BY \"Pay\" DESC", &["cat", "ann"]),
            ("SELECT team_id FROM people GROUP BY team_id HAVING max(age) > 45", &["2"]),
            ("SELECT DISTINCT ON (team_id) name FROM people WHERE team_id IS NOT NULL ORDER BY team_id, age", &["bob", "cat"]),
            ("SELECT name FROM people ORDER BY doc->>'k' DESC LIMIT 1", &["dan"]),
            ("SELECT name, rank() OVER (ORDER BY age) AS r FROM people ORDER BY name LIMIT 2", &["ann|3", "bob|2"]),
            ("SELECT count(*) FILTER (WHERE age < 45) FROM people", &["3"]),
            ("SELECT p.name FROM people AS p WHERE EXISTS (SELECT 1 FROM teams t WHERE t.id = p.team_id AND t.budget > 150)", &["cat"]),
            ("SELECT (SELECT city FROM teams t WHERE t.id = p.team_id) FROM people p ORDER BY age DESC", &["rome", "oslo", "oslo", "-"]),
    ];

    // Act
    let answers = answers(&fixture, cases);

    // Assert
    assert_answers(cases, &answers);
}

#[test]
fn should_read_columns_that_only_a_clause_of_a_join_names() {
    // Arrange
    let fixture = people_and_teams("unread-columns-join");
    let cases: &[Case] = &[
            ("SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id ORDER BY t.budget DESC, p.age", &["cat", "bob", "ann"]),
            ("SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id WHERE t.city = 'oslo' AND p.\"Pay\" > 8", &["bob"]),
            ("SELECT t.name, sum(p.\"Pay\") FROM people p JOIN teams t ON t.id = p.team_id GROUP BY t.name ORDER BY max(p.age) DESC", &["blue|8", "red|16"]),
            ("SELECT t.name FROM teams t LEFT JOIN people p ON p.team_id = t.id AND p.age > 35 WHERE p.id IS NULL", &["green"]),
            ("SELECT t.name, p.name FROM teams t LEFT JOIN people p ON p.team_id = t.id ORDER BY t.id, p.age", &["red|bob", "red|ann", "blue|cat", "green|-"]),
            ("SELECT p.name, t.name FROM teams t RIGHT JOIN people p ON p.team_id = t.id ORDER BY p.id", &["ann|red", "bob|red", "cat|blue", "dan|-"]),
            ("SELECT count(*) FROM teams t FULL JOIN people p ON p.team_id = t.id", &["5"]),
            ("SELECT a.name, b.name FROM people a JOIN people b ON a.team_id = b.team_id AND a.age > b.age", &["ann|bob"]),
            ("SELECT p.name FROM people p, teams t WHERE p.team_id = t.id AND t.budget = 200", &["cat"]),
            ("SELECT count(*) FROM people p CROSS JOIN teams t WHERE p.age * 10 > t.budget", &["9"]),
    ];

    // Act
    let answers = answers(&fixture, cases);

    // Assert
    assert_answers(cases, &answers);
}

#[test]
fn should_read_columns_that_only_a_later_join_or_subquery_names() {
    // Arrange
    let fixture = people_and_teams("unread-columns-nested");
    let cases: &[Case] = &[
            ("SELECT a.name FROM people a JOIN teams t ON t.id = a.team_id JOIN people b ON b.age < a.age AND b.team_id = t.id", &["ann"]),
            ("SELECT t.name, x.top FROM teams t JOIN LATERAL (SELECT max(p.age) AS top FROM people p WHERE p.team_id = t.id) x ON true ORDER BY t.budget", &["red|40", "blue|50", "green|-"]),
            ("SELECT s.name FROM (SELECT p.name, p.age, t.city FROM people p JOIN teams t ON t.id = p.team_id) s WHERE s.city = 'oslo' ORDER BY s.age", &["bob", "ann"]),
            ("WITH j AS (SELECT p.id AS pid, t.budget FROM people p JOIN teams t ON t.id = p.team_id) SELECT name FROM people JOIN j ON j.pid = people.id WHERE j.budget = 100 ORDER BY age", &["bob", "ann"]),
            ("SELECT p.name FROM people p JOIN teams t ON t.id = p.team_id WHERE EXISTS (SELECT 1 FROM people q WHERE q.team_id = t.id AND q.age < p.age)", &["ann"]),
            ("SELECT p.name, (SELECT count(*) FROM people q WHERE q.\"Pay\" > p.\"Pay\") FROM people p JOIN teams t ON t.id = p.team_id ORDER BY p.id", &["ann|2", "bob|0", "cat|1"]),
    ];

    // Act
    let answers = answers(&fixture, cases);

    // Assert
    assert_answers(cases, &answers);
}

#[test]
fn should_keep_every_column_of_a_whole_row() {
    // Arrange
    let fixture = people_and_teams("unread-columns-whole-row");
    let cases: &[Case] = &[
            ("SELECT t.* FROM people p JOIN teams t ON t.id = p.team_id WHERE p.name = 'cat'", &["2|blue|rome|200"]),
            ("SELECT * FROM teams t JOIN people p ON t.id = p.team_id WHERE p.name = 'cat' AND p.doc IS NULL", &[]),
            ("SELECT to_jsonb(teams)->>'city' FROM teams WHERE id = 3", &["bern"]),
    ];

    // Act
    let answers = answers(&fixture, cases);

    // Assert
    assert_answers(cases, &answers);
}

#[test]
fn should_read_columns_that_a_joined_write_names() {
    // Arrange
    let fixture = people_and_teams("unread-columns-joined-write");

    // Act
    let _ = fixture.rows("UPDATE people SET age = age + t.budget FROM teams t WHERE t.id = people.team_id AND t.city = 'oslo'");
    let _ = fixture
        .rows("DELETE FROM people USING teams t WHERE t.id = people.team_id AND t.name = 'blue'");

    // Assert
    assert_eq!(
        lines(
            &fixture,
            "SELECT name, age, \"Pay\", doc->>'k' FROM people ORDER BY id"
        ),
        ["ann|140|7|a", "bob|130|9|b", "dan|20|6|d"]
    );
}

#[test]
fn should_read_columns_that_a_query_with_a_generated_source_names() {
    // Arrange
    let fixture = people_and_teams("unread-columns-generated");
    let cases: &[Case] = &[
            ("SELECT g.i, s.n, s.a FROM generate_series(1, 1) AS g(i), (SELECT t.name AS n, p.age AS a FROM teams t RIGHT JOIN people p ON p.team_id = t.id) s ORDER BY s.a", &["1|-|20", "1|red|30", "1|red|40", "1|blue|50"]),
            ("SELECT s.n, s.a FROM unnest(ARRAY[1]) AS g(i), (SELECT t.name AS n, p.age AS a FROM teams t FULL JOIN people p ON p.team_id = t.id) s ORDER BY s.n, s.a", &["blue|50", "green|-", "red|30", "red|40", "-|20"]),
            ("SELECT p.name, g.i FROM teams t RIGHT JOIN people p ON p.team_id = t.id JOIN generate_series(1, 300) AS g(i) ON g.i = t.budget ORDER BY p.id", &["ann|100", "bob|100", "cat|200"]),
            ("SELECT p.name, g.i FROM teams t FULL JOIN people p ON p.team_id = t.id CROSS JOIN LATERAL generate_series(1, t.budget / 100) AS g(i) ORDER BY p.id, g.i", &["ann|1", "bob|1", "cat|1", "cat|2", "-|1", "-|2", "-|3"]),
            ("SELECT p.name, x.i FROM teams t RIGHT JOIN people p ON p.team_id = t.id LEFT JOIN LATERAL (SELECT g.i FROM generate_series(1, 300) AS g(i) WHERE g.i = t.budget) x ON true ORDER BY p.id", &["ann|100", "bob|100", "cat|200", "dan|-"]),
    ];
    // Without ORDER BY the rows are pulled one source at a time.
    let pulled = cases
        .iter()
        .map(|(sql, _)| sql.split(" ORDER BY ").next().expect("a query"))
        .map(|sql| {
            let mut rows = lines(&fixture, sql);
            rows.sort();
            rows
        });

    // Act
    let answers = pulled.collect::<Vec<_>>();

    // Assert
    for ((sql, expected), answer) in cases.iter().zip(&answers) {
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(answer, &expected, "{sql}");
    }
}
