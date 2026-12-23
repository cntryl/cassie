use super::SourceColumns;
use crate::sql::ast::{QuerySource, QueryStatement};

fn columns(sql: &str) -> Option<SourceColumns> {
    let parsed = crate::sql::parse_statement(sql).expect("statement");
    let plan = cassie_planner::logical::plan(&parsed.statement).expect("plan");
    SourceColumns::of(&plan, &[])
}

/// Which of a table's columns `a` to `f` the query reads.
fn read(sql: &str) -> String {
    let columns = columns(sql).expect("a query that names its columns");
    ["a", "b", "c", "d", "e", "f"]
        .into_iter()
        .filter(|name| columns.reads(name))
        .collect()
}

#[test]
fn should_read_the_columns_that_any_clause_names() {
    // Arrange
    let queries = [
        ("SELECT a FROM t", "a"),
        ("SELECT t.a, upper(b) FROM t WHERE c = 1", "abc"),
        ("SELECT count(*) FROM t", ""),
        ("SELECT count(b) FROM t GROUP BY c HAVING max(d) > 1", "bcd"),
        ("SELECT a FROM t ORDER BY b LIMIT 1", "ab"),
        ("SELECT DISTINCT ON (c) a FROM t", "ac"),
        (
            "SELECT sum(a) FILTER (WHERE b > 1) OVER (PARTITION BY c ORDER BY d) FROM t",
            "abcd",
        ),
        ("SELECT CASE WHEN a = 1 THEN b ELSE c END FROM t", "abc"),
        ("SELECT a FROM t UNION SELECT b FROM u", "ab"),
        ("WITH x AS (SELECT a, b FROM t) SELECT a FROM x", "ab"),
        ("SELECT s.a FROM (SELECT a, b FROM t WHERE c = 1) s", "abc"),
        ("SELECT t.a FROM t JOIN u ON t.b = u.c", "abc"),
        ("SELECT a FROM t JOIN u USING (d)", "ad"),
        (
            "SELECT a FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.b = t.c)",
            "abc",
        ),
        (
            "SELECT a, (SELECT max(b) FROM u WHERE u.c = t.d) FROM t",
            "abcd",
        ),
        ("SELECT a FROM t WHERE b IN (SELECT c FROM u)", "abc"),
        ("SELECT m.x FROM t, unnest(t.b) AS m(x)", "b"),
    ];

    for (sql, expected) in queries {
        // Act
        let read = read(sql);

        // Assert
        assert_eq!(read, expected, "{sql}");
    }
}

#[test]
fn should_read_whole_rows_when_a_query_may_need_them() {
    // Arrange
    let queries = [
        "SELECT * FROM t",
        "SELECT t.* FROM t",
        "SELECT t FROM t",
        "SELECT to_jsonb(x) FROM t AS x",
        "SELECT a FROM t JOIN (SELECT * FROM u) s ON s.b = t.b",
        "SELECT x.p FROM t AS x(p, q)",
        "SELECT a FROM t WHERE a = (SELECT max(b) FROM (SELECT * FROM u) s)",
    ];

    for sql in queries {
        // Act
        let columns = columns(sql);

        // Assert
        assert!(columns.is_none(), "{sql}");
    }
}

#[test]
fn should_match_stored_names_without_folding_quoted_ones() {
    // Arrange
    let folded = columns("SELECT Amount FROM t").expect("columns");
    let quoted = columns("SELECT \"Amount\" FROM t").expect("columns");

    // Act
    let reads = [folded.reads("amount"), quoted.reads("Amount")];

    // Assert
    assert_eq!(reads, [true, true]);
}

#[test]
fn should_keep_join_condition_columns_when_the_plan_runs_its_joins_itself() {
    // Arrange
    let sql = "SELECT t.a FROM t JOIN u ON t.b = u.c JOIN v USING (d)";
    let columns = columns(sql).expect("columns");

    // Act
    let keeps = columns.joined_rows();

    // Assert
    assert_eq!(
        ["a", "b", "c", "d", "e"].map(keeps),
        [true, true, true, true, false]
    );
}

/// The columns that rows of the query's outermost join keep.
fn joined(sql: &str) -> String {
    let parsed = crate::sql::parse_statement(sql).expect("statement");
    let QueryStatement::Select(select) = &parsed.statement else {
        panic!("a SELECT");
    };
    let QuerySource::Join { on, .. } = &select.source else {
        panic!("a join");
    };
    let columns = columns(sql).expect("columns").for_join(on, None);
    let keeps = columns.joined_rows();
    ["_id", "a", "b", "c", "d"]
        .into_iter()
        .filter(|name| keeps(name))
        .collect()
}

#[test]
fn should_keep_only_what_reads_the_rows_of_a_join() {
    // Arrange
    let queries = [
        ("SELECT t.a FROM t JOIN u ON t.b = u.c", "abc"),
        (
            "SELECT s.a FROM (SELECT a, b, d FROM t WHERE d = 1) s JOIN u ON s.b = u.b",
            "ab",
        ),
        ("SELECT count(*) FROM t CROSS JOIN u", ""),
        // Rows with equal keys are ordered by identity.
        (
            "SELECT t.a FROM t JOIN u ON t.b = u.c ORDER BY t.a",
            "_idabc",
        ),
    ];

    for (sql, expected) in queries {
        // Act
        let kept = joined(sql);

        // Assert
        assert_eq!(kept, expected, "{sql}");
    }
}
