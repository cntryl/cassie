//! A condition beside `search()` compares the values of the columns, and the
//! columns of the result have their types (#2410). The rows that a search read
//! by itself held the stored text, so `n > 1` on a NUMERIC column found nothing.

use super::support_read_equivalence::{sql, with_fixture};
use super::support_typed_search::{
    create_marks, create_types, wrong_answers, TypedTable, CONDITIONS, SUBQUERIES,
};

const HYBRID: &str = "hybrid_score(search_score(body, 'alpha'), vector_score(v, '[1,0,0]'))";
const RANKED: &str = "WHERE search(body, 'alpha') ORDER BY s DESC LIMIT 5";

#[test]
fn should_keep_the_same_rows_for_a_typed_condition_on_every_text_plan() {
    with_fixture("typed_text_conditions", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        let plain = TypedTable::create(cassie, session, "plain");
        let indexed = TypedTable::create(cassie, session, "indexed");
        for index in [
            "CREATE INDEX indexed_body ON indexed USING fulltext (body)",
            "CREATE INDEX indexed_group ON indexed (g)",
        ] {
            sql(cassie, session, index);
        }
        let read = |table: &str, tail: &str| {
            format!(
                "SELECT _id, search_score(body, 'alpha') AS s FROM {table} \
                 WHERE search(body, 'alpha') AND ({{condition}}) {tail}"
            )
        };
        let by_score = "ORDER BY search_score(body, 'alpha') DESC LIMIT 9";
        let same_group = "AND g = 7 ORDER BY s DESC LIMIT 9";
        let table = "SELECT _id FROM plain WHERE {condition}";

        // Act
        let wrong = wrong_answers(
            cassie,
            session,
            &CONDITIONS,
            &[
                (&plain, table.to_owned()),
                (&plain, read("plain", "")),
                (&plain, read("plain", "ORDER BY s DESC LIMIT 9")),
                (&indexed, read("indexed", "")),
                (&indexed, read("indexed", "LIMIT 9")),
                (&indexed, read("indexed", "ORDER BY s DESC")),
                (&indexed, read("indexed", "ORDER BY s DESC LIMIT 9")),
                (&indexed, read("indexed", by_score)),
                (&indexed, read("indexed", same_group)),
            ],
        );

        // Assert
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    });
}

#[test]
fn should_run_the_subquery_of_a_condition_on_every_text_plan() {
    with_fixture("subquery_text_conditions", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        create_marks(cassie, session);
        let plain = TypedTable::create(cassie, session, "plain");
        let indexed = TypedTable::create(cassie, session, "indexed");
        for index in [
            "CREATE INDEX indexed_body ON indexed USING fulltext (body)",
            "CREATE INDEX indexed_group ON indexed (g)",
        ] {
            sql(cassie, session, index);
        }
        let read = |table: &str, tail: &str| {
            format!(
                "SELECT _id, search_score(body, 'alpha') AS s FROM {table} \
                 WHERE search(body, 'alpha') AND ({{condition}}) {tail}"
            )
        };

        // Act
        let wrong = wrong_answers(
            cassie,
            session,
            &SUBQUERIES,
            &[
                (&plain, read("plain", "")),
                (&plain, read("plain", "ORDER BY s DESC LIMIT 9")),
                (&indexed, read("indexed", "")),
                (&indexed, read("indexed", "ORDER BY s DESC LIMIT 9")),
                (
                    &indexed,
                    read("indexed", "AND g = 7 ORDER BY s DESC LIMIT 9"),
                ),
            ],
        );

        // Assert
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    });
}

#[test]
fn should_keep_the_same_rows_for_a_typed_condition_on_every_hybrid_plan() {
    with_fixture("typed_hybrid_conditions", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        let plain = TypedTable::create(cassie, session, "plain");
        let indexed = TypedTable::create(cassie, session, "indexed");
        for index in [
            "CREATE INDEX indexed_body ON indexed USING fulltext (body)",
            "CREATE INDEX indexed_v ON indexed USING hnsw (v vector_l2_ops)",
            "CREATE INDEX indexed_group ON indexed (g)",
        ] {
            sql(cassie, session, index);
        }
        let read = |table: &str, tail: &str| {
            format!(
                "SELECT _id, {HYBRID} AS s FROM {table} \
                 WHERE search(body, 'alpha') AND ({{condition}}) {tail}"
            )
        };

        // Act
        let wrong = wrong_answers(
            cassie,
            session,
            &CONDITIONS,
            &[
                (&plain, read("plain", "ORDER BY s DESC LIMIT 9")),
                (&indexed, read("indexed", "ORDER BY s DESC")),
                (&indexed, read("indexed", "ORDER BY s DESC LIMIT 9")),
                (
                    &indexed,
                    read("indexed", &format!("ORDER BY {HYBRID} DESC LIMIT 9")),
                ),
                (
                    &indexed,
                    read("indexed", "AND g = 7 ORDER BY s DESC LIMIT 9"),
                ),
            ],
        );

        // Assert
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    });
}

#[test]
fn should_return_the_columns_of_a_search_with_their_types() {
    with_fixture("typed_search_columns", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        TypedTable::create(cassie, session, "plain");
        TypedTable::create(cassie, session, "indexed");
        sql(
            cassie,
            session,
            "CREATE INDEX indexed_body ON indexed USING fulltext (body)",
        );
        let columns = "n, r, d, ts, tz, span, j, m, a, c, p, v, n AS again";
        let score = "search_score(body, 'alpha') AS s";
        let expected = (1..=3)
            .map(|key| {
                let query = format!("SELECT {columns} FROM plain WHERE k = {key}");
                sql(cassie, session, &query).rows()[0].clone()
            })
            .collect::<Vec<_>>();

        // Act
        let found = ["plain", "indexed"].map(|table| {
            ["", "ORDER BY s DESC LIMIT 1"].map(|tail| {
                (1..=3)
                    .map(|key| {
                        let query = format!(
                            "SELECT {columns}, {score} FROM {table} \
                             WHERE search(body, 'alpha') AND k = {key} {tail}"
                        );
                        let mut row = sql(cassie, session, &query).rows()[0].clone();
                        row.pop();
                        row
                    })
                    .collect::<Vec<_>>()
            })
        });

        // Assert
        for rows in found.iter().flatten() {
            assert_eq!(rows, &expected);
        }
    });
}

#[test]
fn should_calculate_with_the_columns_of_a_ranked_search() {
    with_fixture("typed_search_calculations", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        TypedTable::create(cassie, session, "plain");
        TypedTable::create(cassie, session, "indexed");
        sql(
            cassie,
            session,
            "CREATE INDEX indexed_body ON indexed USING fulltext (body)",
        );
        let columns = "k, n, r, d, ts, tz, span, j, m, a, c, p";
        let calculations = "q.k, q.n + 1, q.r * 2, q.d + 1, q.ts + INTERVAL '1 day', \
             q.tz + INTERVAL '1 day', q.span * 2, jsonb_typeof(q.j), q.j > '1', q.m < 'ok', \
             q.a[1] + 1, q.c[1] = 'ab', (q.p).b * 2";
        let over = |source: &str| {
            format!("SELECT {calculations} FROM (SELECT {columns}{source}) q ORDER BY q.k")
        };
        let searched = format!(", search_score(body, 'alpha') AS s FROM indexed {RANKED}");
        let join = format!(
            "SELECT count(*) FROM plain t JOIN \
             (SELECT ts, search_score(body, 'alpha') AS s FROM indexed {RANKED}) q ON q.ts = t.ts"
        );
        let expected = sql(cassie, session, &over(" FROM plain WHERE k <> 5"));

        // Act
        let found = sql(cassie, session, &over(&searched));
        let joined = sql(cassie, session, &join);

        // Assert
        assert_eq!(found.rows().len(), 5);
        assert_eq!(found.rows(), expected.rows());
        assert_eq!(joined.rows()[0][0], cassie::types::Value::Int64(8));
    });
}
