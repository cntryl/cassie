//! Projected widths, labels, and types through nested SQL queries.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;
use crate::support_type_metadata_contract::{assert_success, execute_cycle, Frames};

fn simple(sql: &str) -> Step {
    Step::ThroughReady(vec![wire::simple_query_frame(sql)])
}

fn both_protocols(sql: &str) -> [Step; 2] {
    [
        simple(sql),
        Step::ThroughReady(execute_cycle(sql, None, 0, true)),
    ]
}

fn assert_rows(frames: &Frames, columns: &[(&str, i32)], rows: &[&[Option<&str>]]) {
    assert_success(frames);
    let mut found = false;
    for (_, body) in frames.iter().filter(|(tag, _)| *tag == b'T') {
        let actual = wire::parse_row_description(body);
        assert_eq!(
            actual
                .iter()
                .map(|field| (field.name.as_str(), field.type_oid))
                .collect::<Vec<_>>(),
            columns,
        );
        found = true;
    }
    assert!(found, "at least one RowDescription");
    let actual = wire::data_rows(frames);
    let decoded = actual
        .iter()
        .map(|row| row.iter().map(Option::as_deref).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let expected: Vec<_> = rows.iter().map(|row| row.to_vec()).collect();
    assert_eq!(decoded, expected);
}

fn assert_errors(frames: &[Frames], state: &str) {
    for frames in frames {
        assert_eq!(wire::error_code(frames).as_deref(), Some(state));
        assert_eq!(wire::data_rows(frames), Vec::<Vec<Option<String>>>::new());
    }
}

#[test]
fn should_infer_projected_set_width_through_parenthesized_cte_operands() {
    // Arrange
    let steps = [
        "WITH u AS ((SELECT 1 AS v) INTERSECT ALL SELECT 1) SELECT v FROM u",
        "WITH u AS (SELECT 1 AS v EXCEPT ALL (SELECT 1 UNION ALL SELECT 2)) SELECT v FROM u",
        "WITH u AS ((SELECT 1 AS v, 2 AS w) EXCEPT ALL SELECT 1) SELECT v FROM u",
    ]
    .into_iter()
    .flat_map(both_protocols)
    .collect();

    // Act
    let batches = run_script("projected-set-width", steps);

    // Assert
    for frames in &batches[..2] {
        assert_rows(frames, &[("v", 23)], &[&[Some("1")]]);
    }
    for frames in &batches[2..4] {
        assert_rows(frames, &[("v", 23)], &[]);
    }
    assert_errors(&batches[4..], "42601");
}

#[test]
fn should_describe_scalar_sublinks_using_lexically_visible_cte_types() {
    // Arrange
    let mut steps = vec![simple("CREATE TABLE shadowed_cte (v INT)")];
    steps.extend(
        [
            "WITH src AS (SELECT 1 AS x) SELECT (SELECT x FROM src) AS pick",
            "WITH shadowed_cte AS (SELECT 'one'::TEXT AS v) SELECT (SELECT v FROM shadowed_cte) AS pick",
            "WITH src AS (SELECT 1 AS x WHERE FALSE) SELECT (SELECT x FROM src) AS pick",
        ]
        .into_iter()
        .flat_map(both_protocols),
    );

    // Act
    let batches = run_script("typed-cte-scalar-sublinks", steps);

    // Assert
    assert_success(&batches[0]);
    for frames in &batches[1..3] {
        assert_rows(frames, &[("pick", 23)], &[&[Some("1")]]);
    }
    for frames in &batches[3..5] {
        assert_rows(frames, &[("pick", 25)], &[&[Some("one")]]);
    }
    for frames in &batches[5..] {
        assert_rows(frames, &[("pick", 23)], &[&[None]]);
    }
}

#[test]
fn should_check_scalar_wildcard_width_before_reading_empty_sources() {
    // Arrange
    let mut steps = vec![simple("CREATE TABLE wide_scalar_input (a INT, b TEXT)")];
    steps.extend(
        [
            "SELECT (SELECT * FROM wide_scalar_input WHERE FALSE) AS pick",
            "SELECT (SELECT * FROM (SELECT 1 AS a, 2 AS b WHERE FALSE) d) AS pick",
            "WITH q AS (SELECT 1 AS a, 2 AS b WHERE FALSE) SELECT (SELECT * FROM q) AS pick",
            "WITH q AS (SELECT 1 AS a WHERE FALSE) SELECT (SELECT * FROM q) AS pick",
        ]
        .into_iter()
        .flat_map(both_protocols),
    );

    // Act
    let batches = run_script("scalar-wildcard-width-on-empty-input", steps);

    // Assert
    assert_success(&batches[0]);
    assert_errors(&batches[1..7], "42601");
    for frames in &batches[7..] {
        assert_rows(frames, &[("pick", 23)], &[&[None]]);
    }
}

#[test]
fn should_keep_leading_with_in_scope_for_parenthesized_set_operands() {
    // Arrange
    let steps = [
        "WITH t AS (SELECT 1 AS v) (SELECT v FROM t) UNION ALL SELECT 2 ORDER BY 1 DESC",
        "WITH t AS (SELECT 1 AS v) SELECT v FROM t UNION ALL (SELECT 2) ORDER BY 1 DESC",
    ]
    .into_iter()
    .flat_map(both_protocols)
    .collect();

    // Act
    let batches = run_script("with-parenthesized-set-operands", steps);

    // Assert
    for frames in &batches {
        assert_rows(frames, &[("v", 23)], &[&[Some("2")], &[Some("1")]]);
    }
}

#[test]
fn should_expand_qualified_wildcard_slots_with_duplicate_source_labels() {
    // Arrange
    let steps = [
        "SELECT q.* FROM (SELECT 1 AS v, 2 AS v) q",
        "WITH q AS (SELECT 1 AS v, 2 AS v) SELECT q.* FROM q",
        "SELECT q.v FROM (SELECT 1 AS v, 2 AS v) q",
        "WITH q AS (SELECT 1 AS v, 2 AS v) SELECT q.v FROM q",
    ]
    .into_iter()
    .flat_map(both_protocols)
    .collect();

    // Act
    let batches = run_script("duplicate-qualified-wildcard-labels", steps);

    // Assert
    for frames in &batches[..4] {
        assert_rows(frames, &[("v", 23), ("v", 23)], &[&[Some("1"), Some("2")]]);
    }
    assert_errors(&batches[4..], "42702");
}

#[test]
fn should_preserve_qualified_wildcard_slot_identity_in_joined_views() {
    // Arrange
    let derived = "SELECT q.*, u.x FROM (SELECT 1 AS v, 'two'::TEXT AS v) q \
                   CROSS JOIN (SELECT 3 AS x) u";
    let cte = "WITH q AS (SELECT 1 AS v, 'two'::TEXT AS v) \
               SELECT q.*, u.x FROM (SELECT 3 AS x) u CROSS JOIN q";
    let create = format!("CREATE VIEW named_positions(first_v, second_v, x) AS {derived}");
    let mut steps = both_protocols(derived).into_iter().collect::<Vec<_>>();
    steps.extend(both_protocols(cte));
    steps.push(simple(&create));
    steps.extend(both_protocols(
        "SELECT first_v, second_v, x FROM named_positions",
    ));

    // Act
    let batches = run_script("joined-qualified-wildcard-positions", steps);

    // Assert
    for frames in &batches[..4] {
        assert_rows(
            frames,
            &[("v", 23), ("v", 25), ("x", 23)],
            &[&[Some("1"), Some("two"), Some("3")]],
        );
    }
    assert_success(&batches[4]);
    for frames in &batches[5..] {
        assert_rows(
            frames,
            &[("first_v", 23), ("second_v", 25), ("x", 23)],
            &[&[Some("1"), Some("two"), Some("3")]],
        );
    }
}

#[test]
fn should_keep_resolved_null_types_across_downstream_set_operations() {
    // Arrange
    let steps = [
        "WITH s AS (SELECT NULL AS v EXCEPT ALL SELECT 1::INT) SELECT v FROM s UNION ALL SELECT TRUE",
        "WITH s AS (SELECT NULL AS v EXCEPT ALL SELECT 1::INT) SELECT v FROM s UNION ALL SELECT 2::INT ORDER BY 1 NULLS FIRST",
    ]
    .into_iter()
    .flat_map(both_protocols)
    .collect();

    // Act
    let batches = run_script("resolved-null-set-types", steps);

    // Assert
    assert_errors(&batches[..2], "42804");
    for frames in &batches[2..] {
        assert_rows(frames, &[("v", 23)], &[&[None], &[Some("2")]]);
    }
}

#[test]
fn should_describe_delimited_duplicate_slots_from_the_selected_join_namespace() {
    // Arrange
    let query = r#"SELECT q.* FROM (SELECT decode('ff','hex') AS "a.b") u
        CROSS JOIN (SELECT 1 AS "a.b", 'two'::text AS "a.b") q"#;
    let create = format!("CREATE VIEW dotted_slots(first_v, second_v) AS {query}");
    let mut steps = both_protocols(query).into_iter().collect::<Vec<_>>();
    steps.push(simple(&create));
    steps.extend(both_protocols("SELECT first_v, second_v FROM dotted_slots"));

    // Act
    let batches = run_script("delimited-qualified-wildcard-slots", steps);

    // Assert
    for frames in &batches[..2] {
        assert_rows(
            frames,
            &[("a.b", 23), ("a.b", 25)],
            &[&[Some("1"), Some("two")]],
        );
    }
    assert_success(&batches[2]);
    for frames in &batches[3..] {
        assert_rows(
            frames,
            &[("first_v", 23), ("second_v", 25)],
            &[&[Some("1"), Some("two")]],
        );
    }
}

#[test]
fn should_keep_a_parenthesized_set_operands_own_with_scope() {
    // Arrange
    let query = "WITH t AS (SELECT 1 AS v) \
                 (WITH t AS (SELECT 3 AS v) SELECT v FROM t) \
                 UNION ALL SELECT v FROM t ORDER BY 1";
    let steps = both_protocols(query).into_iter().collect();

    // Act
    let batches = run_script("parenthesized-nested-with-set-operand", steps);

    // Assert
    for frames in &batches {
        assert_rows(frames, &[("v", 23)], &[&[Some("1")], &[Some("3")]]);
    }
}
