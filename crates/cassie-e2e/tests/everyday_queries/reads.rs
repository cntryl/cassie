use super::fixture::{scalar, small_budget_fixture};
use cassie::types::Value;

#[test]
fn should_return_every_row_of_a_table() {
    // Arrange
    let fixture = small_budget_fixture("everyday-return-every-row-of-a-table");

    // Act
    let rows = fixture.rows("SELECT * FROM items");

    // Assert
    assert_eq!(rows.len(), 1_000);
}

#[test]
fn should_sort_a_table_by_its_primary_key() {
    // Arrange
    let fixture = small_budget_fixture("everyday-sort-a-table-by-its-primary-key");

    // Act
    let rows = fixture.rows("SELECT id FROM items ORDER BY id DESC");

    // Assert
    assert_eq!(rows[0][0], Value::Int64(1_000));
}

#[test]
fn should_sort_a_table_by_an_unindexed_column() {
    // Arrange
    let fixture = small_budget_fixture("everyday-sort-a-table-by-an-unindexed-column");

    // Act
    let rows = fixture.rows("SELECT id, body FROM items ORDER BY amount");

    // Assert
    assert_eq!(rows.len(), 1_000);
}

#[test]
fn should_return_the_first_rows_of_an_unindexed_order() {
    // Arrange
    let fixture = small_budget_fixture("everyday-return-the-first-rows-of-an-unindexed-or");

    // Act
    let rows = fixture.rows("SELECT id FROM items ORDER BY amount LIMIT 1");

    // Assert
    assert_eq!(rows[0][0], Value::Int64(1_000));
}

#[test]
fn should_return_the_first_rows_ordered_by_an_expression() {
    // Arrange
    let fixture = small_budget_fixture("everyday-return-the-first-rows-ordered-by-an-expr");

    // Act
    let rows = fixture.rows("SELECT id FROM items ORDER BY lower(code) LIMIT 1");

    // Assert
    assert_eq!(rows[0][0], Value::Int64(1));
}

#[test]
fn should_return_distinct_values_of_a_column() {
    // Arrange
    let fixture = small_budget_fixture("everyday-return-distinct-values-of-a-column");

    // Act
    let rows = fixture.rows("SELECT DISTINCT grp FROM items");

    // Assert
    assert_eq!(rows.len(), 10);
}

#[test]
fn should_return_one_row_for_each_distinct_on_key() {
    // Arrange
    let fixture = small_budget_fixture("everyday-return-one-row-for-each-distinct-on-key");

    // Act
    let rows = fixture.rows("SELECT DISTINCT ON (grp) grp, id FROM items ORDER BY grp, amount");

    // Assert
    assert_eq!(rows.len(), 10);
}

#[test]
fn should_count_the_rows_of_a_derived_table() {
    // Arrange
    let fixture = small_budget_fixture("everyday-count-the-rows-of-a-derived-table");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT id, amount FROM items) AS s WHERE s.amount >= 0",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_count_the_rows_of_a_common_table_expression() {
    // Arrange
    let fixture = small_budget_fixture("everyday-count-the-rows-of-a-common-table-express");

    // Act
    let count = scalar(
        &fixture,
        "WITH x AS (SELECT id, amount FROM items) SELECT count(*) FROM x",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_count_the_rows_of_a_materialized_common_table_expression() {
    // Arrange
    let fixture = small_budget_fixture("everyday-count-the-rows-of-a-materialized-common-");

    // Act
    let count = scalar(
        &fixture,
        "WITH x AS MATERIALIZED (SELECT id, amount FROM items) SELECT count(*) FROM x",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_number_the_rows_of_a_table() {
    // Arrange
    let fixture = small_budget_fixture("everyday-number-the-rows-of-a-table");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT row_number() OVER (ORDER BY amount) AS n FROM items) AS s",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_rank_rows_within_groups() {
    // Arrange
    let fixture = small_budget_fixture("everyday-rank-rows-within-groups");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT row_number() OVER (PARTITION BY grp ORDER BY amount) AS n FROM items) AS s WHERE n = 1",
    );

    // Assert
    assert_eq!(count, 10);
}

#[test]
fn should_combine_two_tables_with_union() {
    // Arrange
    let fixture = small_budget_fixture("everyday-combine-two-tables-with-union");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT id FROM items UNION SELECT item_id FROM parts) AS s",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_append_two_tables_with_union_all() {
    // Arrange
    let fixture = small_budget_fixture("everyday-append-two-tables-with-union-all");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT id FROM items UNION ALL SELECT item_id FROM parts) AS s",
    );

    // Assert
    assert_eq!(count, 2_000);
}

#[test]
fn should_intersect_two_tables() {
    // Arrange
    let fixture = small_budget_fixture("everyday-intersect-two-tables");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT id FROM items INTERSECT SELECT item_id FROM parts) AS s",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_subtract_one_table_from_another() {
    // Arrange
    let fixture = small_budget_fixture("everyday-subtract-one-table-from-another");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM (SELECT id FROM items EXCEPT SELECT item_id FROM parts) AS s",
    );

    // Assert
    assert_eq!(count, 0);
}

#[test]
fn should_collect_a_column_into_one_string() {
    // Arrange
    let fixture = small_budget_fixture("everyday-collect-a-column-into-one-string");

    // Act
    let count = scalar(
        &fixture,
        "SELECT CAST(length(string_agg(code, ',')) AS BIGINT) FROM items",
    );

    // Assert
    assert_eq!(count, 4_892);
}

#[test]
fn should_collect_a_column_into_a_json_array() {
    // Arrange
    let fixture = small_budget_fixture("everyday-collect-a-column-into-a-json-array");

    // Act
    let count = scalar(
        &fixture,
        "SELECT CAST(json_array_length(json_agg(amount)) AS BIGINT) FROM items",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_keep_values_found_by_an_uncorrelated_subquery() {
    // Arrange
    let fixture = small_budget_fixture("everyday-keep-values-found-by-an-uncorrelated-sub");

    // Act
    let count = scalar(
        &fixture,
        "SELECT count(*) FROM items WHERE id IN (SELECT item_id FROM parts)",
    );

    // Assert
    assert_eq!(count, 1_000);
}

#[test]
fn should_count_a_generated_series() {
    // Arrange
    let fixture = small_budget_fixture("everyday-count-a-generated-series");

    // Act
    let count = scalar(&fixture, "SELECT count(*) FROM generate_series(1, 4000)");

    // Assert
    assert_eq!(count, 4_000);
}
