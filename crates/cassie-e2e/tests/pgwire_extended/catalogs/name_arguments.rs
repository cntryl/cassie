//! `name` columns as text arguments, as catalog queries of clients use them.

use crate::support_wire_sessions::with_wire_fixture;

fn row(values: &[&str]) -> Vec<Option<String>> {
    values
        .iter()
        .map(|value| Some((*value).to_owned()))
        .collect()
}

#[test]
fn should_accept_a_name_column_for_every_text_argument() {
    // Arrange
    let statements = [
        ("SELECT n ~ 'b', n !~ 'b', n ~* 'B' FROM named", "t f t"),
        ("SELECT 'abc' ~ n, v ~ n, n ~ v FROM named", "t t t"),
        ("SELECT n LIKE 'a%', n SIMILAR TO 'a%' FROM named", "t t"),
        (
            "SELECT regexp_like(n, 'b'), regexp_count(n, 'b'), regexp_replace(n, 'b', 'x') \
             FROM named",
            "t 1 axc",
        ),
        (
            "SELECT split_part(n, 'b', 2), replace(n, 'b', 'x'), strpos(n, 'c') FROM named",
            "c axc 3",
        ),
        (
            "SELECT left(n, 1), right(n, 1), reverse(n), ascii(n) FROM named",
            "a c cba 97",
        ),
        (
            "SELECT translate(n, 'a', 'z'), string_agg(n, ',') FROM named GROUP BY n",
            "zbc abc",
        ),
    ];

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE named (id INT PRIMARY KEY, n NAME, v VARCHAR(8))")
            .await;
        session
            .rows("INSERT INTO named VALUES (1, 'abc', 'abc')")
            .await;
        let mut actual = Vec::new();
        for (sql, _) in statements {
            actual.push((sql, session.rows(sql).await));
        }
        actual
    });

    // Assert
    let expected = statements.map(|(sql, values)| {
        let values: Vec<_> = values.split(' ').collect();
        (sql, vec![row(&values)])
    });
    assert_eq!(actual, expected);
}

#[test]
fn should_accept_an_untyped_pattern_for_a_name_column() {
    // Arrange
    let sql = "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname ~ $1";
    let expected = vec![row(&["information_schema"])];

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.extended_rows(sql, &["^information_s"]).await
    });

    // Assert
    assert_eq!(actual, expected);
}

/// The statements that psql 18 sends for `\dn` and `\dt`.
#[test]
fn should_answer_the_list_commands_of_psql() {
    // Arrange
    let schemas = "SELECT n.nspname AS \"Name\",\n  \
         pg_catalog.pg_get_userbyid(n.nspowner) AS \"Owner\"\n\
         FROM pg_catalog.pg_namespace n\n\
         WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'\nORDER BY 1;";
    let tables = "SELECT n.nspname as \"Schema\",\n  c.relname as \"Name\",\n  \
         CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' \
         WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' \
         WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' \
         WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as \"Type\",\n  \
         pg_catalog.pg_get_userbyid(c.relowner) as \"Owner\"\n\
         FROM pg_catalog.pg_class c\n     \
         LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n     \
         LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam\n\
         WHERE c.relkind IN ('r','p','')\n      AND n.nspname <> 'pg_catalog'\n      \
         AND n.nspname !~ '^pg_toast'\n      AND n.nspname <> 'information_schema'\n  \
         AND pg_catalog.pg_table_is_visible(c.oid)\nORDER BY 1,2;";
    let expected = (
        vec![
            row(&["app", "root"]),
            row(&["cassie_graph", "root"]),
            row(&["public", "root"]),
        ],
        vec![row(&["public", "items", "table", "root"])],
    );

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("CREATE SCHEMA app").await;
        session
            .rows("CREATE TABLE items (id INT PRIMARY KEY)")
            .await;
        (session.rows(schemas).await, session.rows(tables).await)
    });

    // Assert
    assert_eq!(actual, expected);
}
