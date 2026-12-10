use super::{plan, token, vector, with_pair, Pair, Value, COL, ROW};

const OWNER: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
const ALTERNATE_OWNER: &str = "{A0EEBC999C0B4EF8BB6D6BB9BD380A11}";
const DATE_BETWEEN: &str = "occurred_on BETWEEN DATE '2026-01-01' AND DATE '2026-01-03'";

fn create_facts(pair: &Pair) {
    pair.create(
        "facts",
        "partition_key TEXT, owner_id UUID, occurred_on DATE, amount NUMERIC(18,2), candidate TEXT",
        &format!(
            "('p1','{OWNER}','2026-01-01',-0.01,'{OWNER}'), \
             ('p1','00000000-0000-0000-0000-000000000002','2026-01-02',10.25,'{OWNER}'), \
             ('p1','{OWNER}','2026-01-04',99.00,'{OWNER}'), \
             ('p1',NULL,'2026-01-02',12.00,'{OWNER}'), \
             ('p1','{OWNER}',NULL,1.00,'{OWNER}'), \
             ('p2','{OWNER}','2026-01-02',20.00,'invalid uuid')"
        ),
    );
}

#[test]
fn should_preserve_uuid_literal_date_range_truth_on_vector_batches() {
    // Arrange
    with_pair(|pair| {
        create_facts(pair);
        for (literal, truth_test, count, amount) in [
            (OWNER, "", 1, "-0.01"),
            (ALTERNATE_OWNER, "", 1, "-0.01"),
            (OWNER, " IS UNKNOWN", 2, "13.00"),
        ] {
            let query = format!(
                "SELECT COUNT(*), SUM(amount) FROM {{facts}} WHERE \
                 (partition_key = 'p1' AND owner_id = CAST('{literal}' AS UUID) \
                  AND {DATE_BETWEEN}){truth_test}"
            );
            let heap = pair.run(&Pair::resolved(&query, "facts", ROW));
            let sql = Pair::resolved(&query, "facts", COL);
            let explained = plan(pair, &sql);
            let before = vector(pair);

            // Act
            let column = pair
                .cassie
                .execute_sql(&pair.session, &sql, vec![])
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column.rows(), heap, "{sql}");
            assert_eq!(
                column.rows(),
                [vec![Value::Int64(count), Value::from(amount)]],
                "{sql}"
            );
            assert_eq!(column.columns()[1].type_oid, 1700, "{sql}");
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert!(delta.batches > 0, "{sql}");
            assert_eq!(delta.row_documents_built, 0, "{sql}");
        }
    });
}

#[test]
fn should_keep_a_dynamic_uuid_cast_beside_date_between_on_the_row_path() {
    // Arrange
    with_pair(|pair| {
        create_facts(pair);
        let query = format!(
            "SELECT COUNT(*) FROM {{facts}} WHERE partition_key = 'p1' \
             AND owner_id = CAST(candidate AS UUID) AND {DATE_BETWEEN}"
        );
        let heap = pair.run(&Pair::resolved(&query, "facts", ROW));
        let sql = Pair::resolved(&query, "facts", COL);
        let explained = plan(pair, &sql);
        let before = vector(pair);

        // Act
        let column = pair.run(&sql);
        let delta = vector(pair).since(before);

        // Assert
        assert_eq!(column, heap);
        assert_eq!(column, vec![vec![Value::Int64(1)]]);
        assert_eq!(
            token(&explained, "column_vector"),
            "fallback",
            "{explained}"
        );
        assert_eq!(delta.batches, 0);
        assert!(delta.row_documents_built > 0);
    });
}
