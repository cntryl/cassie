use super::*;
#[test]
fn should_project_primary_key_functional_dependencies_with_grouped_aggregates() {
    // Arrange
    let fixture = grouping_fixture("issue-804-grouping-functional-dependency");

    // Act
    let result = fixture.execute(
        "SELECT id, label, SUM(amount) FROM issue_804_group_values GROUP BY id ORDER BY id",
    );

    // Assert
    assert_eq!(
        result.expect("primary-key dependent projection").rows(),
        &[
            vec![
                Value::Int64(1),
                Value::String("e".to_owned()),
                Value::Int64(2)
            ],
            vec![
                Value::Int64(2),
                Value::String("e".to_owned()),
                Value::Int64(3)
            ],
            vec![
                Value::Int64(3),
                Value::String("w".to_owned()),
                Value::Int64(5)
            ],
        ]
    );
}

pub(super) fn grouped_output_fixture(label: &str) -> support_sql_fixture::SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE grouped_output (id INT PRIMARY KEY, g INT, v INT)",
            "INSERT INTO grouped_output VALUES (10,1,1),(5,2,5),(6,2,10)",
        ],
    )
}

#[test]
fn should_read_each_grouped_aggregate_even_when_its_output_label_is_reused() {
    // Arrange
    let fixture = grouped_output_fixture("issue-1708-grouped-result-slots");
    let cases: [(&str, &[[i64; 2]]); 3] = [
        ("SELECT min(id) AS g, count(*) AS c FROM grouped_output GROUP BY grouped_output.g ORDER BY c", &[[10,1],[5,2]]),
        ("SELECT min(id) AS repeated, max(id) AS repeated FROM grouped_output GROUP BY g ORDER BY g", &[[10,10],[5,6]]),
        ("SELECT min(id) AS g, count(*) AS c FROM grouped_output GROUP BY ROLLUP(g) ORDER BY c", &[[10,1],[5,2],[5,3]]),
    ];

    // Act
    let results = cases.map(|(query, _)| fixture.execute(query));

    // Assert
    for (result, (query, expected)) in results.into_iter().zip(cases) {
        let expected = expected
            .iter()
            .map(|row| row.map(Value::Int64).to_vec())
            .collect::<Vec<_>>();
        assert_eq!(
            result
                .unwrap_or_else(|error| panic!("{query}: {error}"))
                .rows(),
            expected
        );
    }
}

#[test]
fn should_run_global_aggregation_for_an_aggregate_only_in_order_by() {
    // Arrange
    let fixture = grouped_output_fixture("issue-1713-order-only-global-aggregate");
    let queries = [
        "SELECT 1 FROM grouped_output ORDER BY count(*)",
        "SELECT 1 FROM grouped_output WHERE FALSE ORDER BY count(*)",
        "SELECT g FROM grouped_output GROUP BY g ORDER BY count(*) DESC",
    ];

    // Act
    let results = queries.map(|query| fixture.execute(query));

    // Assert
    let expected = [
        vec![vec![Value::Int64(1)]],
        vec![vec![Value::Int64(1)]],
        vec![vec![Value::Int64(2)], vec![Value::Int64(1)]],
    ];
    for (result, (query, expected)) in results.into_iter().zip(queries.into_iter().zip(expected)) {
        assert_eq!(
            result
                .unwrap_or_else(|error| panic!("{query}: {error}"))
                .rows(),
            expected
        );
    }
}

#[test]
fn should_preserve_parenthesized_expression_identity_in_grouped_queries() {
    // Arrange
    let fixture = grouped_output_fixture("issue-1715-grouped-expression-trees");
    let cases: [(&str, &[&[i64]]); 7] = [
        ("SELECT sum((id-g)-v), sum(id-(g-v)) FROM grouped_output", &[&[0,32]]),
        ("SELECT sum(DISTINCT (id-g)-v), sum(DISTINCT id-(g-v)) FROM grouped_output", &[&[0,32]]),
        ("SELECT count(*) FILTER (WHERE (id-g)-v>0), count(*) FILTER (WHERE id-(g-v)>0) FROM grouped_output", &[&[1,3]]),
        ("SELECT (id-g)-v AS a, id-(g-v) AS b, count(*) FROM grouped_output GROUP BY a,b ORDER BY a", &[&[-6,14,1],&[-2,8,1],&[8,10,1]]),
        ("SELECT g, sum((id-g)-v) FROM grouped_output GROUP BY g HAVING sum(id-(g-v)) > 12 ORDER BY g", &[&[2,-8]]),
        ("SELECT sum((id-g)-v) FROM grouped_output", &[&[0]]),
        ("SELECT sum(id-(g-v)) FROM grouped_output", &[&[32]]),
    ];

    // Act
    let results = cases.map(|(query, _)| fixture.execute(query));

    // Assert
    for (result, (query, expected)) in results.into_iter().zip(cases) {
        let expected = expected
            .iter()
            .map(|row| row.iter().copied().map(Value::Int64).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert_eq!(
            result
                .unwrap_or_else(|error| panic!("{query}: {error}"))
                .rows(),
            expected
        );
    }
}

#[test]
fn should_distinguish_aggregate_filter_lists_containing_sql_delimiters() {
    // Arrange
    let fixture = grouped_output_fixture("aggregate-filter-list-boundaries");
    let sql = "SELECT count(*) FILTER (WHERE 'a' IN ('a'',''b','c')), \
                      count(*) FILTER (WHERE 'a' IN ('a','b'',''c')) \
               FROM grouped_output";

    // Act
    let rows = fixture.rows(sql);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(0), Value::Int64(3)]]);
}
