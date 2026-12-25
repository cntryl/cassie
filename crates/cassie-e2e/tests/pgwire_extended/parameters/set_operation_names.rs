//! A parameter that empties the first parts of a set operation leaves the
//! names of its columns as they are (#2461).

use crate::support_wire_sessions::{text_rows, with_wire_fixture};

const SETUP: [&str; 2] = [
    "CREATE TABLE parts (ky TEXT, qty INT, price INT)",
    "INSERT INTO parts VALUES ('m1', 3, 100)",
];

const QUERY: &str = "SELECT qty, price FROM (SELECT ky, qty, price FROM parts WHERE qty > $1 \
     UNION ALL SELECT ky, qty, price FROM parts WHERE qty > $1 \
     UNION ALL SELECT ky, price, qty FROM parts) s ORDER BY qty";

#[test]
fn should_keep_the_first_names_when_a_parameter_empties_the_first_parts() {
    // Arrange
    let expected = [text_rows("3:100 3:100 100:3"), text_rows("100:3")];

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        [
            session.extended_rows(QUERY, &["1"]).await,
            session.extended_rows(QUERY, &["50"]).await,
        ]
    });

    // Assert
    assert_eq!(found, expected);
}
