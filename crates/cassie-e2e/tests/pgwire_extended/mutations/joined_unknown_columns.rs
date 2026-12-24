//! A prepared write is refused for a column its joined relation does not have,
//! before it runs (#2219).

use crate::support_wire_sessions::with_wire_fixture;

const SETUP: [&str; 2] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE nov (id INT PRIMARY KEY, w INT)",
];

const UNKNOWN: [&str; 4] = [
    "DELETE FROM held USING nov y WHERE held.id = y.id AND y.v > $1",
    "UPDATE held SET v = y.v + $1 FROM nov y WHERE held.id = y.id",
    "MERGE INTO held USING nov y ON held.id = y.id WHEN MATCHED AND y.v = $1 THEN DELETE",
    "DELETE FROM held WHERE nope = $1",
];

#[test]
fn should_refuse_to_prepare_a_write_that_names_an_unknown_column() {
    // Arrange
    let expected = UNKNOWN.map(|sql| (sql, Some("42703".to_owned())));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut outcomes = Vec::new();
        for sql in UNKNOWN {
            outcomes.push((sql, session.prepare_error(sql).await));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}
