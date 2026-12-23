use crate::parse_statement;

/// Statements with one space between words. Each is also a statement with any
/// other separator there.
const DECLARATIONS: [&str; 24] = [
    "CREATE TABLE s2 (id BIGINT PRIMARY KEY, v TEXT NOT NULL DEFAULT 'a  b')",
    "CREATE TABLE IF NOT EXISTS s2 (id BIGINT, CONSTRAINT s2_pk PRIMARY KEY (id))",
    "CREATE INDEX s_v ON s (v)",
    "CREATE UNIQUE INDEX s_u ON s (v) WHERE v <> 'a  b'",
    "CREATE VIEW sv AS SELECT * FROM s",
    "CREATE SCHEMA sch",
    "CREATE SEQUENCE sq START WITH 5 INCREMENT BY 2",
    "CREATE TYPE mood AS ENUM ('sad', 'very  happy')",
    "CREATE DOMAIN positive AS INT CHECK (VALUE > 0)",
    "CREATE ROLE reader LOGIN",
    "ALTER TABLE s ADD COLUMN w BIGINT",
    "ALTER TABLE s DROP COLUMN w",
    "ALTER TABLE s ALTER COLUMN w SET NOT NULL",
    "ALTER TABLE s RENAME COLUMN w TO x",
    "ALTER TABLE s ADD CONSTRAINT s_u UNIQUE (v)",
    "ALTER TABLE s DROP CONSTRAINT s_u",
    "ALTER SEQUENCE sq RESTART WITH 1",
    "DROP TABLE IF EXISTS s2 CASCADE",
    "DROP INDEX s_v",
    "DROP VIEW sv",
    "DROP SCHEMA sch",
    "COMMENT ON TABLE s IS 'two  spaces'",
    "START TRANSACTION ISOLATION LEVEL REPEATABLE READ",
    "TRUNCATE TABLE s",
];

/// `sql` with `separator` for every space outside a string.
fn spaced(sql: &str, separator: &str) -> String {
    sql.split('\'')
        .enumerate()
        .map(|(part, text)| {
            if part % 2 == 0 {
                text.replace(' ', separator)
            } else {
                text.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("'")
}

#[test]
fn should_read_a_declaration_with_any_space_between_its_words() {
    for sql in DECLARATIONS {
        let expected = parse_statement(sql).expect(sql).statement;
        for separator in ["  ", "\n", "\r\n\t", " /* note */ ", " -- note\n"] {
            // Arrange
            let written = spaced(sql, separator);

            // Act
            let parsed = parse_statement(&written);

            // Assert
            let parsed = parsed.unwrap_or_else(|error| panic!("{written}: {error}"));
            let printed = separator.escape_debug().to_string();
            assert_eq!(
                format!("{:?}", parsed.statement).replace(&printed, " "),
                format!("{expected:?}").replace(&printed, " "),
                "{written}"
            );
            assert_eq!(parsed.raw_sql, written);
        }
    }
}

#[test]
fn should_keep_the_query_of_a_view_as_written() {
    // Arrange
    let sql = "CREATE  VIEW sv AS  SELECT id,\n  v FROM s  WHERE v = 'a  b'";

    // Act
    let parsed = parse_statement(sql).expect("view");

    // Assert
    assert!(format!("{:?}", parsed.statement).contains(r"SELECT id,\n  v FROM s  WHERE v = 'a  b'"));
}

#[test]
fn should_point_at_the_written_place_of_an_error_in_a_declaration() {
    // Arrange
    let narrow = "ALTER TABLE s ADD CONSTRAINT p PRIMARY KEY (id) DEFERRABLE";
    let wide = "ALTER   TABLE s ADD CONSTRAINT p PRIMARY KEY (id) DEFERRABLE";

    // Act
    let positions = [narrow, wide].map(|sql| {
        parse_statement(sql)
            .expect_err("constraint timing")
            .position()
    });

    // Assert
    assert!(positions[0].is_some());
    assert_eq!(positions[1], positions[0].map(|position| position + 2));
}
