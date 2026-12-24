//! A condition beside a vector search compares the values of the columns, with
//! every index and without one (#2410). The rows that the exact scan and the
//! rerank tested held the stored text, so `n > 1` on a NUMERIC column found
//! nothing.

use super::support_read_equivalence::{sql, with_fixture};
use super::support_typed_search::{
    create_marks, create_types, wrong_answers, TypedTable, CONDITIONS, SUBQUERIES,
};
use super::support_vector_filtered::Counters;
use cassie::types::Value;

const DISTANCE: &str = "vector_distance(v, '[1,0,0]')";

#[test]
fn should_keep_the_same_rows_for_a_typed_condition_on_every_vector_plan() {
    with_fixture("typed_vector_conditions", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        let plain = TypedTable::create(cassie, session, "plain");
        let hnsw = TypedTable::create(cassie, session, "hnsw");
        let ivf = TypedTable::create(cassie, session, "ivf");
        for index in [
            "CREATE INDEX hnsw_v ON hnsw USING hnsw (v vector_l2_ops)",
            "CREATE INDEX hnsw_g ON hnsw (g)",
            "CREATE INDEX ivf_v ON ivf USING ivfflat (v vector_l2_ops) WITH (lists = 2)",
            "CREATE INDEX ivf_g ON ivf (g)",
        ] {
            sql(cassie, session, index);
        }
        let read = |table: &str, tail: &str| {
            format!("SELECT _id, {DISTANCE} AS s FROM {table} WHERE ({{condition}}) {tail}")
        };
        let by_distance = format!("ORDER BY {DISTANCE} LIMIT 9");
        let same_group = "AND g = 7 ORDER BY s LIMIT 9";
        let same_group_by_distance = format!("AND g = 7 {by_distance}");
        let operator = "SELECT _id, v <-> '[1,0,0]' AS s FROM hnsw \
             WHERE ({condition}) AND g = 7 ORDER BY v <-> '[1,0,0]' LIMIT 9";

        // Act
        let wrong = wrong_answers(
            cassie,
            session,
            &CONDITIONS,
            &[
                (&plain, read("plain", "ORDER BY s")),
                (&plain, read("plain", "ORDER BY s LIMIT 9")),
                (&plain, read("plain", &by_distance)),
                (&hnsw, read("hnsw", "ORDER BY s LIMIT 9")),
                (&hnsw, read("hnsw", same_group)),
                (&hnsw, read("hnsw", &same_group_by_distance)),
                (&hnsw, operator.to_owned()),
                (&ivf, read("ivf", "ORDER BY s LIMIT 9")),
                (&ivf, read("ivf", same_group)),
                (&ivf, read("ivf", &same_group_by_distance)),
            ],
        );

        // Assert
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    });
}

#[test]
fn should_run_the_subquery_of_a_condition_on_every_vector_plan() {
    with_fixture("subquery_vector_conditions", |cassie, session| {
        // Arrange
        create_types(cassie, session);
        create_marks(cassie, session);
        let plain = TypedTable::create(cassie, session, "plain");
        let hnsw = TypedTable::create(cassie, session, "hnsw");
        for index in [
            "CREATE INDEX hnsw_v ON hnsw USING hnsw (v vector_l2_ops)",
            "CREATE INDEX hnsw_g ON hnsw (g)",
        ] {
            sql(cassie, session, index);
        }
        let read = |table: &str, tail: &str| {
            format!("SELECT _id, {DISTANCE} AS s FROM {table} WHERE ({{condition}}) {tail}")
        };

        // Act
        let wrong = wrong_answers(
            cassie,
            session,
            &SUBQUERIES,
            &[
                (&plain, read("plain", "ORDER BY s")),
                (&plain, read("plain", "ORDER BY s LIMIT 9")),
                (&hnsw, read("hnsw", "ORDER BY s LIMIT 9")),
                (&hnsw, read("hnsw", "AND g = 7 ORDER BY s LIMIT 9")),
            ],
        );

        // Assert
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    });
}

#[test]
fn should_rerank_index_candidates_by_the_types_of_a_condition() {
    with_fixture("typed_vector_rerank", |cassie, session| {
        // Arrange
        let mut found = Vec::new();
        for (table, index) in [
            ("hnsw", "hnsw (v vector_l2_ops)"),
            ("ivf", "ivfflat (v vector_l2_ops) WITH (lists = 2)"),
        ] {
            let columns = "k INT, g INT, v VECTOR(3), n NUMERIC(8,2)";
            sql(
                cassie,
                session,
                &format!("CREATE TABLE {table} ({columns})"),
            );
            let rows = (1..=300)
                .map(|key| format!("({key}, 7, '[{key},0,0]', {key} / 100.0)"))
                .collect::<Vec<_>>()
                .join(", ");
            for statement in [
                format!("INSERT INTO {table} VALUES {rows}"),
                format!("CREATE INDEX {table}_v ON {table} USING {index}"),
                format!("CREATE INDEX {table}_g ON {table} (g)"),
            ] {
                sql(cassie, session, &statement);
            }
            // The group has more rows than are reranked without an index.
            let query = format!(
                "SELECT k, v <-> '[1,0,0]' AS s FROM {table} \
                 WHERE g = 7 AND n <> 0.01 ORDER BY s LIMIT 1"
            );

            // Act
            found.push(sql(cassie, session, &query).rows().to_vec());
        }

        // Assert
        for rows in &found {
            assert_eq!(rows, &[vec![Value::Int64(2), Value::Float64(1.0)]]);
        }
        assert_eq!(Counters::read(cassie).filtered_ann, 2);
    });
}
