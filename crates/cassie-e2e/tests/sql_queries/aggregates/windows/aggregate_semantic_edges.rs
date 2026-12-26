use super::*;
#[test]
fn should_apply_exclusion_modes_to_grouped_window_aggregates() {
    // Arrange
    let fixture = sql_fixture(
        "issue-806-grouped-window-aggregate-exclusion",
        &[
            "CREATE TABLE issue_806_grouped_window_values (score INT, amount INT)",
            "INSERT INTO issue_806_grouped_window_values VALUES (1,10),(2,20),(2,30),(3,40)",
        ],
    );

    // Act
    let result = fixture.execute(
        "SELECT score, amount, SUM(amount) OVER (ORDER BY score GROUPS BETWEEN CURRENT ROW AND CURRENT ROW EXCLUDE TIES), SUM(amount) OVER (ORDER BY score GROUPS BETWEEN CURRENT ROW AND CURRENT ROW EXCLUDE GROUP), SUM(amount) OVER (ORDER BY score GROUPS BETWEEN CURRENT ROW AND CURRENT ROW EXCLUDE CURRENT ROW) FROM issue_806_grouped_window_values ORDER BY score, amount",
    );

    // Assert
    assert_eq!(
        result
            .expect("window aggregates apply each exclusion mode to peer rows")
            .rows(),
        &[
            vec![
                Value::Int64(1),
                Value::Int64(10),
                Value::Int64(10),
                Value::Null,
                Value::Null,
            ],
            vec![
                Value::Int64(2),
                Value::Int64(20),
                Value::Int64(20),
                Value::Null,
                Value::Int64(30),
            ],
            vec![
                Value::Int64(2),
                Value::Int64(30),
                Value::Int64(30),
                Value::Null,
                Value::Int64(20),
            ],
            vec![
                Value::Int64(3),
                Value::Int64(40),
                Value::Int64(40),
                Value::Null,
                Value::Null,
            ],
        ]
    );
}

#[test]
fn should_apply_each_exclusion_mode_to_rows_window_aggregates() {
    // Arrange
    let fixture = sql_fixture(
        "issue-806-rows-frame-aggregate-exclusions",
        &[
            "CREATE TABLE issue_806_rows_exclusion_values (score INT, amount INT)",
            "INSERT INTO issue_806_rows_exclusion_values VALUES (1,10),(2,20),(2,30),(3,40)",
        ],
    );

    // Act
    let result = fixture.execute(
        "SELECT score, amount, \
         SUM(amount) OVER (ORDER BY score ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE NO OTHERS), \
         SUM(amount) OVER (ORDER BY score ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE CURRENT ROW), \
         SUM(amount) OVER (ORDER BY score ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE GROUP), \
         SUM(amount) OVER (ORDER BY score ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE TIES) \
         FROM issue_806_rows_exclusion_values ORDER BY score, amount",
    );

    // Assert
    assert_eq!(
        result
            .expect("ROWS frames apply each exclusion mode to duplicate peers")
            .rows(),
        &[
            vec![
                Value::Int64(1),
                Value::Int64(10),
                Value::Int64(100),
                Value::Int64(90),
                Value::Int64(90),
                Value::Int64(100),
            ],
            vec![
                Value::Int64(2),
                Value::Int64(20),
                Value::Int64(100),
                Value::Int64(80),
                Value::Int64(50),
                Value::Int64(70),
            ],
            vec![
                Value::Int64(2),
                Value::Int64(30),
                Value::Int64(100),
                Value::Int64(70),
                Value::Int64(50),
                Value::Int64(80),
            ],
            vec![
                Value::Int64(3),
                Value::Int64(40),
                Value::Int64(100),
                Value::Int64(60),
                Value::Int64(60),
                Value::Int64(100),
            ],
        ]
    );
}

pub(super) fn grouped_window_fixture(label: &str) -> crate::support_sql_fixture::SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE grouped_window (id INT PRIMARY KEY, g INT, v INT)",
            "INSERT INTO grouped_window VALUES (10,1,1),(5,2,5),(6,2,10)",
        ],
    )
}

#[test]
fn should_evaluate_computed_group_keys_in_window_inputs() {
    // Arrange
    let fixture = grouped_window_fixture("issue-1710-grouped-window-inputs");
    let query = "SELECT g%2 AS parity, count(g%2) OVER () AS c, \
                 rank() OVER (ORDER BY g%2) AS r, count(*) OVER (PARTITION BY g%2) AS n, \
                 count(*) FILTER (WHERE g%2=1) OVER () AS selected \
                 FROM grouped_window GROUP BY g%2 ORDER BY parity";
    let direct = "SELECT g, count(g) OVER (), rank() OVER (ORDER BY g) \
                  FROM grouped_window GROUP BY g ORDER BY g";

    // Act
    let result = fixture.execute(query);
    let control = fixture.execute(direct);

    // Assert
    let expected = [[0, 2, 1, 1, 1], [1, 2, 2, 1, 1]].map(|row| row.map(Value::Int64).to_vec());
    assert_eq!(result.expect("computed group keys").rows(), &expected);
    let expected = [[1, 2, 1], [2, 2, 2]].map(|row| row.map(Value::Int64).to_vec());
    assert_eq!(control.expect("direct group keys").rows(), &expected);
}

#[test]
fn should_reject_windows_reading_ungrouped_columns_with_sqlstate_42803() {
    // Arrange
    let fixture = grouped_window_fixture("issue-1711-ungrouped-window-inputs");
    let windows = [
        "sum(v) OVER ()",
        "rank() OVER (ORDER BY v)",
        "count(*) OVER (PARTITION BY v)",
        "count(*) FILTER (WHERE v > 0) OVER ()",
    ];

    // Act
    let errors = windows.map(|window| {
        fixture.error(&format!(
            "SELECT g, {window} FROM grouped_window GROUP BY g"
        ))
    });

    // Assert
    for (window, error) in windows.into_iter().zip(errors) {
        assert_eq!(error.sql_state(), "42803", "{window}: {error}");
    }
}

#[test]
fn should_carry_primary_key_dependent_columns_used_only_by_windows() {
    // Arrange
    let fixture = grouped_window_fixture("issue-1711-primary-key-window-inputs");
    let query = "SELECT id, sum(v) OVER () AS total, rank() OVER (ORDER BY v) AS r, \
                 count(*) OVER (PARTITION BY g) AS n, count(*) FILTER (WHERE v > 2) OVER () AS selected \
                 FROM grouped_window GROUP BY id ORDER BY id";

    // Act
    let result = fixture.execute(query);

    // Assert
    let expected = [[5, 16, 2, 2, 2], [6, 16, 3, 2, 2], [10, 16, 1, 1, 2]]
        .map(|row| row.map(Value::Int64).to_vec());
    assert_eq!(
        result.expect("primary-key dependent window inputs").rows(),
        &expected
    );
}

#[test]
fn should_sort_on_a_window_alias_that_shadows_an_input_column() {
    // Arrange
    let fixture = grouped_window_fixture("issue-1714-window-order-output-slot");
    let cases = [
        ("v,id", [[10, 1], [6, 2], [5, 3]]),
        ("2,id", [[10, 1], [6, 2], [5, 3]]),
        ("f.v,id", [[10, 1], [5, 3], [6, 2]]),
    ];
    let ambiguous =
        "SELECT id AS v, rank() OVER (ORDER BY id DESC) AS v FROM grouped_window f ORDER BY v";

    // Act
    let results = cases.map(|(order, _)| {
        fixture.execute(&format!(
            "SELECT id, rank() OVER (ORDER BY id DESC) AS v FROM grouped_window f ORDER BY {order}"
        ))
    });
    let ordinal_with_repeated_label = fixture.rows(
        "SELECT id AS v, rank() OVER (ORDER BY id DESC) AS v FROM grouped_window f ORDER BY 2",
    );
    let error = fixture.error(ambiguous);

    // Assert
    for (result, (order, expected)) in results.into_iter().zip(cases) {
        assert_eq!(
            result
                .unwrap_or_else(|error| panic!("{order}: {error}"))
                .rows(),
            &expected.map(|row| row.map(Value::Int64).to_vec()),
            "ORDER BY {order}",
        );
    }
    assert_eq!(
        ordinal_with_repeated_label,
        [[10, 1], [6, 2], [5, 3]].map(|row| row.map(Value::Int64).to_vec()),
    );
    assert_eq!(error.sql_state(), "42702");
}
