//! One column number across the catalog views after `DROP COLUMN` (#2083).
//! The expected rows are those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: &[&str] = &[
    "CREATE TABLE numbered (a INT, old TEXT, id SERIAL PRIMARY KEY, n INT DEFAULT 7, extra INT)",
    "ALTER TABLE numbered DROP COLUMN old",
    "CREATE INDEX numbered_n ON numbered (n) INCLUDE (extra)",
    "CREATE TABLE parent (old TEXT, id INT PRIMARY KEY)",
    "ALTER TABLE parent DROP COLUMN old",
    "CREATE TABLE child (old TEXT, pid INT REFERENCES parent(id))",
    "ALTER TABLE child DROP COLUMN old",
];

fn assert_rows(name: &str, query: &str, expected: &[&[Option<&str>]]) {
    with_wire_fixture(name, |fixture| async move {
        // Arrange
        let mut admin = fixture.connect().await;
        for statement in SETUP {
            admin.rows(statement).await;
        }

        // Act
        let rows = admin.rows(query).await;

        // Assert
        let expected: Rows = expected
            .iter()
            .map(|row| row.iter().map(|cell| cell.map(str::to_string)).collect())
            .collect();
        assert_eq!(rows, expected, "{query}");
    });
}

#[test]
fn should_show_a_default_beside_its_column_after_an_earlier_drop() {
    assert_rows(
        "column_numbers_defaults",
        "SELECT a.attname, a.attnum, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a \
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         WHERE a.attrelid = 'numbered'::regclass AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY a.attnum",
        &[
            &[Some("a"), Some("1"), None],
            &[
                Some("id"),
                Some("3"),
                Some("nextval('numbered_id_seq'::regclass)"),
            ],
            &[Some("n"), Some("4"), Some("7")],
            &[Some("extra"), Some("5"), None],
        ],
    );
}

#[test]
fn should_number_index_keys_like_attributes_after_a_drop() {
    assert_rows(
        "column_numbers_index",
        "SELECT indkey FROM pg_index WHERE indrelid = 'numbered'::regclass ORDER BY 1",
        &[&[Some("3")], &[Some("4 5")]],
    );
}

#[test]
fn should_number_constraint_keys_like_attributes_after_a_drop() {
    assert_rows(
        "column_numbers_constraints",
        "SELECT contype, conkey::text, confkey::text FROM pg_constraint \
         WHERE conrelid IN ('numbered'::regclass, 'child'::regclass) AND contype IN ('p', 'f') \
         ORDER BY 1",
        &[
            &[Some("f"), Some("{2}"), Some("{2}")],
            &[Some("p"), Some("{3}"), None],
        ],
    );
}

#[test]
fn should_number_information_schema_columns_like_attributes_after_a_drop() {
    assert_rows(
        "column_numbers_information_schema",
        "SELECT column_name, ordinal_position FROM information_schema.columns \
         WHERE table_name = 'numbered' ORDER BY ordinal_position",
        &[
            &[Some("a"), Some("1")],
            &[Some("id"), Some("3")],
            &[Some("n"), Some("4")],
            &[Some("extra"), Some("5")],
        ],
    );
}

#[test]
fn should_point_a_sequence_dependency_at_its_column_after_a_drop() {
    assert_rows(
        "column_numbers_sequence",
        "SELECT refobjsubid FROM pg_depend WHERE refobjid = 'numbered'::regclass \
         AND objid::regclass::text LIKE '%numbered_id_seq'",
        &[&[Some("3")]],
    );
}
