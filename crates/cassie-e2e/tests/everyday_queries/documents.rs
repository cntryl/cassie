use super::fixture::{scalar, small_budget_fixture};
use super::support_sql_fixture::SqlFixture;
use cassie::types::Value;

/// Members of the document. Its text is about 7 KB.
const MEMBERS: i64 = 200;

fn document() -> String {
    let members = (1..=MEMBERS)
        .map(|index| format!("{{\"id\": {index}, \"name\": \"member {index}\"}}"))
        .collect::<Vec<_>>();
    format!(
        "{{\"title\": \"list\", \"members\": [{}]}}",
        members.join(", ")
    )
}

/// `docs` has one row with [`document`] as JSONB, and `raws` one with it as JSON.
fn document_fixture(label: &str) -> SqlFixture {
    let fixture = small_budget_fixture(label);
    for (table, kind) in [("docs", "JSONB"), ("raws", "JSON")] {
        fixture
            .execute(&format!(
                "CREATE TABLE {table} (id BIGINT PRIMARY KEY, body {kind})"
            ))
            .expect("create documents");
        fixture
            .execute(&format!("INSERT INTO {table} VALUES (1, '{}')", document()))
            .expect("store a document");
    }
    fixture
}

fn text(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.rows(sql).as_slice() {
        [row] => match row.as_slice() {
            [Value::String(value)] => value.clone(),
            other => panic!("expected one text from {sql}, got {other:?}"),
        },
        rows => panic!("expected one row from {sql}, got {}", rows.len()),
    }
}

#[test]
fn should_read_back_a_stored_document() {
    // Arrange
    let fixture = document_fixture("everyday-document-read");

    // Act
    let jsonb = text(&fixture, "SELECT CAST(body AS TEXT) FROM docs WHERE id = 1");
    let json = text(&fixture, "SELECT CAST(body AS TEXT) FROM raws WHERE id = 1");

    // Assert
    for stored in [jsonb, json] {
        assert!(stored.contains("\"member 1\""), "{stored}");
        assert!(stored.contains("\"member 200\""), "{stored}");
    }
}

#[test]
fn should_read_one_member_of_a_document() {
    // Arrange
    let fixture = document_fixture("everyday-document-member");

    // Act
    let title = text(&fixture, "SELECT body ->> 'title' FROM docs");
    let name = text(
        &fixture,
        "SELECT body -> 'members' -> 199 ->> 'name' FROM docs",
    );

    // Assert
    assert_eq!(title, "list");
    assert_eq!(name, "member 200");
}

#[test]
fn should_filter_by_what_a_document_contains() {
    // Arrange
    let fixture = document_fixture("everyday-document-contains");

    // Act
    let found = scalar(
        &fixture,
        "SELECT count(*) FROM docs WHERE body @> '{\"title\": \"list\"}'",
    );

    // Assert
    assert_eq!(found, 1);
}

#[test]
fn should_change_one_member_of_a_document() {
    // Arrange
    let fixture = document_fixture("everyday-document-update");

    // Act
    fixture
        .execute("UPDATE docs SET body = jsonb_set(body, '{title}', '\"renamed\"') WHERE id = 1")
        .expect("change a member");

    // Assert
    assert_eq!(
        text(&fixture, "SELECT body ->> 'title' FROM docs"),
        "renamed"
    );
}

#[test]
fn should_count_the_members_of_a_document() {
    // Arrange
    let fixture = document_fixture("everyday-document-count");

    // Act
    let members = scalar(
        &fixture,
        "SELECT CAST(jsonb_array_length(body -> 'members') AS BIGINT) FROM docs",
    );

    // Assert
    assert_eq!(members, MEMBERS);
}

#[test]
fn should_expand_the_members_of_a_document() {
    // Arrange
    let fixture = document_fixture("everyday-document-expand");

    // Act
    let members = scalar(
        &fixture,
        "SELECT count(*) FROM docs, jsonb_array_elements(docs.body -> 'members') AS m(value)",
    );

    // Assert
    assert_eq!(members, MEMBERS);
}
