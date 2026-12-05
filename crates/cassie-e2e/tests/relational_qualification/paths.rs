//! Actual completed-path witnesses for selected and explicitly scalar operators.
use crate::support_relational_paths::capture;
use crate::support_relational_qualification::fixture;

#[test]
fn should_witness_each_selected_operator_completion() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT id FROM r ORDER BY n,id", "sort", "native_primitive_keys"),
        ("SELECT id AS witness_id FROM r ORDER BY n,id LIMIT 2", "top_k", "native_primitive_keys"),
        ("SELECT id FROM r ORDER BY n,id LIMIT 2", "top_k", "bounded_semantic_keys"),
        ("SELECT DISTINCT n FROM r", "distinct", "native_primitive_keys"),
        ("SELECT n FROM sa UNION ALL SELECT n FROM sb", "set", "native_primitive_keys"),
        ("SELECT DISTINCT ON(n) n,id FROM r ORDER BY n,id", "distinct_on", "native_primitive_keys"),
        ("SELECT id,ROW_NUMBER() OVER (ORDER BY n,id) AS rn FROM r", "window", "native_primitive_keys"),
        ("SELECT id FROM r ORDER BY n+1,id", "sort", "scalar_expression_order"),
        ("WITH c AS (SELECT n FROM r) SELECT DISTINCT n FROM c", "distinct", "scalar_cte_materialization"),
        ("SELECT id,FIRST_VALUE(n) OVER (ORDER BY n GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) AS v FROM r", "window", "scalar_window_frame"),
    ];

    // Act
    let observations = cases
        .iter()
        .map(|(sql, _, _)| capture(|| fixture.cassie.execute_sql(&fixture.session, sql, vec![])))
        .collect::<Vec<_>>();
    for ((sql, _, _), (result, events)) in cases.iter().zip(&observations) {
        println!("path {sql}: succeeded={} {events:?}", result.is_ok());
    }

    // Assert
    for ((sql, operator, path), (result, events)) in cases.iter().zip(observations) {
        let result = result.unwrap_or_else(|error| panic!("{sql}: {error}"));
        if *operator == "top_k" {
            let expected = [4, 5].map(|id| vec![cassie::types::Value::Int64(id)]);
            assert_eq!(result.rows(), expected, "{sql}");
        }
        let state = if path.starts_with("scalar_") {
            "documented_scalar_boundary"
        } else {
            "accounted_blocking"
        };
        assert!(
            events.iter().any(|event| event.operator == *operator
                && event.path == *path
                && event.state == state),
            "{sql}: {events:?}"
        );
    }
}

#[test]
fn should_retain_distinct_sort_sibling_events() {
    // Arrange
    let fixture = fixture();

    // Act
    let (result, events) = capture(|| {
        fixture.cassie.execute_sql(
            &fixture.session,
            "SELECT DISTINCT n FROM r ORDER BY n",
            vec![],
        )
    });

    // Assert
    assert_eq!(result.expect("distinct sort").rows().len(), 5);
    for operator in ["distinct", "sort"] {
        assert!(
            events.iter().any(|event| event.operator == operator
                && event.path == "native_primitive_keys"
                && event.state == "accounted_blocking"),
            "{events:?}"
        );
    }
    println!("sibling operator events: {events:?}");
}

#[test]
fn should_isolate_parallel_caller_operator_events() {
    // Arrange
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let cases = [
        ("SELECT DISTINCT n FROM r", "distinct", "native_primitive_keys", 5),
        ("SELECT id,FIRST_VALUE(n) OVER (ORDER BY n GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) AS v FROM r", "window", "scalar_window_frame", 6),
    ];

    // Act
    let handles = cases
        .into_iter()
        .map(|(sql, operator, path, count)| {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                let fixture = fixture();
                barrier.wait();
                let (result, events) =
                    capture(|| fixture.cassie.execute_sql(&fixture.session, sql, vec![]));
                (
                    result.expect("independent scoped query").rows().len(),
                    events,
                    operator,
                    path,
                    count,
                )
            })
        })
        .collect::<Vec<_>>();
    let observations = handles
        .into_iter()
        .map(|handle| handle.join().expect("scoped query thread"))
        .collect::<Vec<_>>();

    // Assert
    for (rows, events, operator, path, count) in observations {
        assert_eq!(rows, count);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(
            (events[0].operator.as_str(), events[0].path.as_str()),
            (operator, path)
        );
        assert_eq!(
            events[0].state,
            if path.starts_with("scalar_") {
                "documented_scalar_boundary"
            } else {
                "accounted_blocking"
            }
        );
        println!("parallel scoped owner {operator}: {events:?}");
    }
}

#[test]
fn should_capture_a_callsite_first_registered_by_an_untraced_thread() {
    // Arrange
    let child_flag = "CASSIE_RELATIONAL_FIRST_CALLSITE_CHILD";
    let is_child = std::env::var_os(child_flag).is_some();

    // Act
    let succeeded = if is_child {
        first_registration_query();
        true
    } else {
        std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "paths::should_capture_a_callsite_first_registered_by_an_untraced_thread",
                "--nocapture",
            ])
            .env(child_flag, "1")
            .output()
            .expect("isolated first-registration process")
            .status
            .success()
    };

    // Assert
    assert!(succeeded, "isolated first-registration probe failed");
}

fn first_registration_query() {
    let captured = fixture();
    let untraced = fixture();
    let sql = "SELECT id FROM r ORDER BY n,id";
    let ((untraced_result, captured_result), events) = capture(|| {
        let untraced_result =
            std::thread::spawn(move || untraced.cassie.execute_sql(&untraced.session, sql, vec![]))
                .join()
                .expect("untraced query thread");
        let captured_result = captured.cassie.execute_sql(&captured.session, sql, vec![]);
        (untraced_result, captured_result)
    });
    let expected = [4, 5, 1, 2, 6, 3].map(|id| vec![cassie::types::Value::Int64(id)]);
    assert_eq!(untraced_result.expect("untraced sort").rows(), expected);
    assert_eq!(captured_result.expect("captured sort").rows(), expected);
    assert_eq!(events.len(), 1, "only the caller's sort is captured");
    assert_eq!(events[0].operator, "sort");
    assert_eq!(events[0].path, "native_primitive_keys");
    assert_eq!(events[0].state, "accounted_blocking");
}

#[test]
fn should_complete_native_sort_for_compound_output_ordinal() {
    // Arrange
    use cassie::types::Value;

    let fixture = fixture();
    let queries = [
        "SELECT n FROM sa UNION ALL SELECT n FROM sb ORDER BY n DESC NULLS LAST",
        "SELECT n FROM sa UNION ALL SELECT n FROM sb ORDER BY 1 DESC NULLS LAST",
    ];
    let expected = [
        Value::Int64(2),
        Value::Int64(1),
        Value::Int64(1),
        Value::Int64(1),
        Value::Null,
        Value::Null,
        Value::Null,
    ]
    .map(|value| vec![value]);

    // Act
    let observations =
        queries.map(|sql| capture(|| fixture.cassie.execute_sql(&fixture.session, sql, vec![])));

    // Assert
    for (sql, (result, events)) in queries.into_iter().zip(observations) {
        assert_eq!(result.expect(sql).rows(), expected, "{sql}");
        assert!(
            events.iter().any(|event| event.operator == "sort"
                && event.path == "native_primitive_keys"
                && event.state == "accounted_blocking"),
            "{sql}: {events:?}"
        );
    }
}
