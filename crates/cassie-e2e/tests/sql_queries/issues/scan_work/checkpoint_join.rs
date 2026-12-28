use cassie::types::Value;

use super::{measured, orders, text_of, NAMED, SCANNED};

/// Refs #1861.
#[test]
fn should_probe_at_most_one_order_for_a_checkpoint_left_join() {
    // Arrange
    let fixture = orders("checkpoint-probe");
    for sql in [
        "CREATE TABLE checkpoint (tenant_id INTEGER PRIMARY KEY, last_event INTEGER NOT NULL)",
        "INSERT INTO checkpoint VALUES (99, 0)",
    ] {
        fixture.execute(sql).expect("checkpoint setup");
    }
    let queries = [200_001, 700].map(|id| {
        format!(
            "SELECT c.last_event, o.id FROM checkpoint AS c LEFT JOIN o \
             ON c.tenant_id = o.tenant_id AND o.id = {id} WHERE c.tenant_id = 99"
        )
    });

    // Act
    let results = queries
        .each_ref()
        .map(|query| measured(&fixture, [SCANNED, NAMED], query));

    // Assert
    let expected = [
        vec![vec![Value::Int64(0), Value::Null]],
        vec![vec![Value::Int64(0), Value::Int64(700)]],
    ];
    for ((query, expected), (rows, [scanned, named])) in queries.iter().zip(expected).zip(results) {
        assert_eq!(rows, expected, "{query}");
        assert!(scanned + named <= 2, "{scanned} + {named} rows: {query}");
    }
}

/// Refs #1861.
#[test]
fn should_report_observed_checkpoint_join_input_work() {
    // Arrange
    let fixture = orders("checkpoint-join-explain");
    for sql in [
        "CREATE TABLE checkpoint (tenant_id INTEGER PRIMARY KEY, last_event INTEGER NOT NULL)",
        "INSERT INTO checkpoint VALUES (99, 0)",
    ] {
        fixture.execute(sql).expect("checkpoint setup");
    }

    // Act
    let observed = [200_001, 700].map(|id| {
        let query = format!(
            "SELECT c.last_event, o.id FROM checkpoint AS c LEFT JOIN o \
             ON c.tenant_id = o.tenant_id AND o.id = {id} WHERE c.tenant_id = 99"
        );
        let rows = fixture.rows(&query);
        let plan = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
        (rows, plan)
    });

    // Assert
    for ((rows, plan), (right, id)) in observed
        .into_iter()
        .zip([(0, Value::Null), (1, Value::Int64(700))])
    {
        assert_eq!(rows, vec![vec![Value::Int64(0), id]]);
        assert!(plan.contains("actual_join_strategy=merge"), "{plan}");
        assert!(
            plan.contains(&format!(
                "join_left_rows=1 join_right_rows={right} join_matched_rows={right} join_output_rows=1"
            )),
            "{plan}"
        );
        assert!(
            plan.contains("observed_source_path=index_candidates"),
            "{plan}"
        );
        assert!(
            plan.contains(&format!("observed_source_rows={}", 1 + right)),
            "{plan}"
        );
    }
}
