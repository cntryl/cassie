use super::fixture::{
    scalar, small_budget_fixture, small_upsert_budget_fixture, small_write_budget_fixture,
};

#[test]
fn should_copy_a_table_with_insert_select() {
    // Arrange
    let fixture = small_write_budget_fixture("everyday-copy-a-table-with-insert-select");

    // Act
    let _ = fixture.rows("INSERT INTO sink SELECT id, body, amount FROM items");

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM sink"), 1_000);
}

#[test]
fn should_insert_a_generated_series() {
    // Arrange
    let fixture = small_write_budget_fixture("everyday-insert-a-generated-series");

    // Act
    let _ = fixture.rows(
        "INSERT INTO sink SELECT i, 'b' || CAST(i AS TEXT), i FROM generate_series(1, 1000) AS g(i)",
    );

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM sink"), 1_000);
}

#[test]
fn should_upsert_from_another_table() {
    // Arrange
    let fixture = small_upsert_budget_fixture("everyday-upsert-from-another-table");

    // Act
    let _ = fixture.rows(
        "INSERT INTO sink SELECT id, body, amount FROM items ON CONFLICT (id) DO UPDATE SET amount = excluded.amount",
    );

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM sink"), 1_000);
}

#[test]
fn should_create_a_table_from_a_query() {
    // Arrange
    let fixture = small_write_budget_fixture("everyday-create-a-table-from-a-query");

    // Act
    let _ = fixture.rows("CREATE TABLE copied AS SELECT * FROM items");

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM copied"), 1_000);
}

#[test]
fn should_update_every_row() {
    // Arrange
    let fixture = small_write_budget_fixture("everyday-update-every-row");

    // Act
    let _ = fixture.rows("UPDATE items SET amount = -1");

    // Assert
    assert_eq!(
        scalar(&fixture, "SELECT count(*) FROM items WHERE amount = -1"),
        1_000
    );
}

#[test]
fn should_update_rows_found_by_an_unindexed_filter() {
    // Arrange
    let fixture = small_budget_fixture("everyday-update-rows-found-by-an-unindexed-filter");

    // Act
    let _ = fixture.rows("UPDATE items SET amount = -1 WHERE grp = 3");

    // Assert
    assert_eq!(
        scalar(&fixture, "SELECT count(*) FROM items WHERE amount = -1"),
        100
    );
}

#[test]
fn should_delete_every_row() {
    // Arrange
    let fixture = small_budget_fixture("everyday-delete-every-row");

    // Act
    let _ = fixture.rows("DELETE FROM items");

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM items"), 0);
}

#[test]
fn should_delete_rows_found_by_an_unindexed_filter() {
    // Arrange
    let fixture = small_budget_fixture("everyday-delete-rows-found-by-an-unindexed-filter");

    // Act
    let _ = fixture.rows("DELETE FROM items WHERE grp = 3");

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM items"), 900);
}

#[test]
fn should_merge_one_table_into_another() {
    // Arrange
    let fixture = small_write_budget_fixture("everyday-merge-one-table-into-another");

    // Act
    let _ = fixture.rows(
        "MERGE INTO sink AS s USING items AS i ON s.id = i.id WHEN MATCHED THEN UPDATE SET amount = i.amount WHEN NOT MATCHED THEN INSERT (id, amount) VALUES (i.id, i.amount)",
    );

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM sink"), 1_000);
}
