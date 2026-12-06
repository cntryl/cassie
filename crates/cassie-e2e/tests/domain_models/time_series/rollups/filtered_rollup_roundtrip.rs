//! A filtered rollup must keep and answer exactly the rows its WHERE predicate selects.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const SETUP: [&str; 2] = [
    "CREATE TABLE rsrc (tenant TEXT, ts TIMESTAMP, n INT, m INT, s TEXT)",
    "INSERT INTO rsrc VALUES \
     ('a', '2024-01-01 00:05:00', 0, 3, 'alpha'), \
     ('a', '2024-01-01 00:10:00', 5, 5, 'beta'), \
     ('a', '2024-01-02 00:10:00', 7, 2, 'alpine'), \
     ('b', '2024-01-01 01:00:00', 2, 9, NULL), \
     ('b', '2024-01-01 02:00:00', NULL, 1, 'gamma'), \
     ('b', '2024-01-02 03:00:00', 10, 10, 'alpha')",
];

const PREDICATES: [&str; 17] = [
    "n > 1",
    "n >= 5",
    "n < 5",
    "n <= 5",
    "n = 5",
    "n <> 5",
    "n > 1 AND m < 9",
    "n > 6 OR m = 1",
    "NOT n > 1",
    "n IN (0, 5, 10)",
    "n BETWEEN 2 AND 7",
    "s IS NULL",
    "s IS NOT NULL",
    "s LIKE 'alp%'",
    "s = 'alpha'",
    "n = m",
    "n > m",
];

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(label, &SETUP)
}

fn query(predicate: &str) -> String {
    format!(
        "SELECT time_bucket('1 day', ts) AS bucket, tenant, COUNT(*) AS total FROM rsrc WHERE {predicate} \
         GROUP BY time_bucket('1 day', ts), tenant ORDER BY bucket, tenant"
    )
}

fn create_rollup(fixture: &SqlFixture, predicate: &str) {
    fixture
        .execute(&format!(
            "CREATE ROLLUP rr ON rsrc USING time_bucket('1 day', ts) GROUP BY tenant \
             AGGREGATES COUNT(*) AS total WHERE {predicate}"
        ))
        .expect("create rollup");
    fixture.execute("REFRESH ROLLUP rr").expect("refresh");
}

#[test]
fn should_answer_comparison_filtered_rollup_with_the_matching_rows() {
    // Arrange
    let fixture = fixture("rollup-filter-comparison");
    let expected = fixture.rows(&query("n > 1"));
    assert_eq!(expected.len(), 4);

    // Act
    create_rollup(&fixture, "n > 1");
    let rows = fixture.rows(&query("n > 1"));

    // Assert
    assert_eq!(rows, expected);
}

#[test]
fn should_match_table_for_every_filter_shape_after_refresh() {
    // Arrange
    let mut mismatches = Vec::new();

    // Act
    for predicate in PREDICATES {
        let fixture = fixture("rollup-filter-shapes");
        let expected = fixture.rows(&query(predicate));
        create_rollup(&fixture, predicate);
        let rows = fixture.rows(&query(predicate));
        if rows != expected {
            mismatches.push(predicate);
        }
    }

    // Assert
    assert!(
        mismatches.is_empty(),
        "mismatching predicates: {mismatches:?}"
    );
}

#[test]
fn should_match_table_for_every_filter_shape_after_refreshing_dml_changes() {
    // Arrange
    let mut mismatches = Vec::new();

    // Act
    for predicate in PREDICATES {
        let fixture = fixture("rollup-filter-dml");
        create_rollup(&fixture, predicate);
        for dml in [
            "INSERT INTO rsrc VALUES ('c', '2024-01-03 00:00:00', 6, 6, 'alpha')",
            "UPDATE rsrc SET n = 100, m = 0 WHERE n = 5",
            "UPDATE rsrc SET n = 5, m = 5, s = 'alpha' WHERE n = 0",
            "DELETE FROM rsrc WHERE tenant = 'b' AND n = 10",
        ] {
            fixture.execute(dml).expect("dml");
            let expected = fixture.rows(&query(predicate));
            fixture.execute("REFRESH ROLLUP rr").expect("refresh");
            if fixture.rows(&query(predicate)) != expected {
                mismatches.push(format!("{predicate} after {dml}"));
            }
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "mismatches: {mismatches:?}");
}

#[test]
fn should_not_answer_a_differently_spelled_predicate_with_wrong_rows() {
    // Arrange
    let fixture = fixture("rollup-filter-respelled");
    let expected = fixture.rows(&query("1 < n"));
    create_rollup(&fixture, "n > 1");

    // Act
    let rows = fixture.rows(&query("1 < n"));

    // Assert
    assert_eq!(rows, expected);
}

#[test]
fn should_hold_the_documented_repro_row() {
    // Arrange
    let fixture = fixture("rollup-filter-repro");
    create_rollup(&fixture, "n > 1");

    // Act
    let rows = fixture.rows(&query("n > 1"));

    // Assert
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][1], Value::String("a".into()));
}

fn canonical_rollup_fixture(label: &str, setup: &[&str]) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    fixture
        .cassie
        .startup()
        .expect("bootstrap canonical catalog");
    for sql in setup {
        fixture.execute(sql).expect("rollup fixture setup");
    }
    fixture
}

fn fresh_rollup(fixture: &SqlFixture, name: &str) -> cassie::catalog::RollupMeta {
    let name =
        cassie::catalog::canonical_relation_name(fixture.cassie.default_database(), "public", name);
    let rollup = fixture
        .cassie
        .catalog
        .get_rollup(&name)
        .expect("rollup metadata");
    assert_eq!(rollup.name, name);
    let generation = fixture
        .cassie
        .midge
        .collection_generation(&rollup.source_collection)
        .expect("source generation");
    assert!(rollup.is_fresh(generation));
    rollup
}

#[test]
fn should_match_a_rollup_only_to_the_same_aggregate_expression_tree() {
    // Arrange
    // FLOAT8 subtraction uses the same operator in stored SQL and bound queries.
    let fixture = canonical_rollup_fixture(
        "issue-1715-rollup-expression-identity",
        &[
            "CREATE TABLE rollup_shapes (tenant TEXT, ts TIMESTAMP, a DOUBLE PRECISION, b DOUBLE PRECISION, c DOUBLE PRECISION)",
            "INSERT INTO rollup_shapes VALUES ('a', '2024-01-01 00:05:00', 10.0, 3.0, 2.0)",
            "CREATE ROLLUP rs ON rollup_shapes USING time_bucket('1 day', ts) GROUP BY tenant AGGREGATES sum((a-b)-c) AS total",
        ],
    );
    let rollup = fresh_rollup(&fixture, "rs");
    let matching = "SELECT time_bucket('1 day', ts) AS bucket, tenant, sum((a-b)-c) AS total FROM rollup_shapes GROUP BY time_bucket('1 day', ts), tenant";
    let distinct = "SELECT time_bucket('1 day', ts) AS bucket, tenant, sum(a-(b-c)) AS total FROM rollup_shapes GROUP BY time_bucket('1 day', ts), tenant";

    // Act
    let matching_rows = fixture.rows(matching);
    let distinct_rows = fixture.rows(distinct);
    let matching_plan = fixture.rows(&format!("EXPLAIN {matching}"));
    let distinct_plan = fixture.rows(&format!("EXPLAIN {distinct}"));

    // Assert
    assert_eq!(matching_rows[0][2], Value::Float64(5.0));
    assert_eq!(distinct_rows[0][2], Value::Float64(9.0));
    assert!(
        matches!(&matching_plan[0][0], Value::String(plan) if plan.contains(&format!("rollup_rewrite={}", rollup.name))),
        "{matching_plan:?}"
    );
    assert!(
        matches!(&distinct_plan[0][0], Value::String(plan) if plan.contains("rollup_rewrite=none"))
    );
}

#[test]
fn should_decline_fresh_legacy_rollup_rows_with_colliding_aggregate_states() {
    // Arrange
    let fixture = canonical_rollup_fixture(
        "rollup-legacy-aggregate-collision",
        &[
            "CREATE TABLE legacy_shapes (tenant TEXT, ts TIMESTAMP, a DOUBLE PRECISION, b DOUBLE PRECISION, c DOUBLE PRECISION)",
            "INSERT INTO legacy_shapes VALUES ('a', '2024-01-01 00:05:00', 10.0, 3.0, 2.0)",
            "CREATE ROLLUP ambiguous ON legacy_shapes USING time_bucket('1 day', ts) GROUP BY tenant AGGREGATES sum((a-b)-c) AS left_sum, sum(a-(b-c)) AS right_sum",
            "CREATE ROLLUP unambiguous ON legacy_shapes USING time_bucket('1 day', ts) GROUP BY tenant AGGREGATES sum(a) AS left_sum, sum(b) AS right_sum",
        ],
    );
    let rollup = fresh_rollup(&fixture, "ambiguous");
    let unambiguous = fresh_rollup(&fixture, "unambiguous");
    let storage = &fixture.cassie.midge;
    let mut documents = storage
        .scan_documents(&rollup.output_collection)
        .expect("stored rollup rows");
    assert_eq!(documents.len(), 1);
    let mut row = documents.pop().expect("stored rollup row");
    // Older refreshes stored the first aggregate state under both aliases.
    row.payload["right_sum"] = row.payload["left_sum"].clone();
    storage
        .put_document(&rollup.output_collection, Some(row.id), row.payload)
        .expect("model the legacy output row");
    let source_generation = storage
        .collection_generation(&rollup.source_collection)
        .expect("source generation");
    assert!(rollup.is_fresh(source_generation));
    let query = "SELECT time_bucket('1 day', ts) AS bucket, tenant, sum((a-b)-c) AS left_sum, sum(a-(b-c)) AS right_sum FROM legacy_shapes GROUP BY time_bucket('1 day', ts), tenant";
    let control = "SELECT time_bucket('1 day', ts) AS bucket, tenant, sum(a) AS total_a, sum(b) FROM legacy_shapes GROUP BY time_bucket('1 day', ts), tenant";

    // Act
    let rows = fixture.rows(query);
    let plan = fixture.rows(&format!("EXPLAIN {query}"));
    let control_rows = fixture.rows(control);
    let control_plan = fixture.rows(&format!("EXPLAIN {control}"));

    // Assert
    assert_eq!(rows[0][2..], [Value::Float64(5.0), Value::Float64(9.0)]);
    assert!(matches!(&plan[0][0], Value::String(plan) if plan.contains("rollup_rewrite=none")));
    assert_eq!(control_rows[0][..2], rows[0][..2]);
    assert_ne!(control_rows[0][0], Value::Null);
    assert_eq!(
        control_rows[0][2..],
        [Value::Float64(10.0), Value::Float64(3.0)]
    );
    assert!(
        matches!(&control_plan[0][0], Value::String(plan) if plan.contains(&format!("rollup_rewrite={}", unambiguous.name))),
        "{control_plan:?}"
    );
}
