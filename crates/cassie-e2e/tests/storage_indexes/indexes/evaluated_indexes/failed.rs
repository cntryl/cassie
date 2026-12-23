//! An index that cannot be built, because no key can be computed for a row.

use super::upgrade::Database;

/// More rows than one transaction of an index build writes.
const ROWS: usize = 5_001;

#[test]
fn should_build_other_indexes_after_one_failed_on_a_row() {
    // Arrange
    let database = Database::new("evaluated-index-failed");
    let server = database.start();
    server.rows("CREATE TABLE f (id INT PRIMARY KEY, z INT, d DOUBLE PRECISION)");
    server.rows("INSERT INTO f VALUES (1, 0, 1e308), (2, 4, 1)");
    let before = server.entries("f").len();

    // Act
    let failed = [
        "CREATE INDEX f_e ON f ((8 / z))",
        "CREATE UNIQUE INDEX f_u ON f ((8 / z))",
        "CREATE INDEX f_c ON f (id) WHERE 8 / z > 1",
        "CREATE INDEX f_d ON f ((d * 10))",
    ]
    .map(|sql| server.outcome(sql));
    let next = server.outcome("CREATE INDEX f_z ON f (z)");
    let entries = server.entries("f").len();
    server.rows("UPDATE f SET z = 2 WHERE id = 1");
    let repeated = server.outcome("CREATE INDEX f_e ON f ((8 / z))");

    // Assert
    assert_eq!(failed[..3], ["22012"; 3]);
    assert_ne!(failed[3], "ok");
    assert_eq!([next, repeated], ["ok"; 2]);
    assert_eq!(entries, before + 2, "only the index on z adds entries");
    assert_eq!(server.ids("SELECT id FROM f WHERE 8 / z = 4"), [1]);
}

#[test]
fn should_start_after_an_index_failed_on_a_row() {
    // Arrange
    let database = Database::new("evaluated-index-failed-restart");
    let server = database.start();
    server.rows("CREATE TABLE f (id INT PRIMARY KEY, z INT)");
    server.rows("INSERT INTO f VALUES (1, 0), (2, 4)");
    let failed = server.outcome("CREATE INDEX f_e ON f ((8 / z))");
    drop(server);

    // Act
    let server = database.start();

    // Assert
    assert_eq!(failed, "22012");
    assert_eq!(server.ids("SELECT id FROM f ORDER BY id"), [1, 2]);
    assert_eq!(server.outcome("INSERT INTO f VALUES (3, 0)"), "ok");
    assert_eq!(server.outcome("CREATE INDEX f_z ON f (z)"), "ok");
}

#[test]
fn should_remove_the_entries_that_a_failed_build_already_stored() {
    // Arrange
    let database = Database::new("evaluated-index-failed-entries");
    let server = database.start();
    server.rows("CREATE TABLE f (z INT)");
    server.rows(&format!(
        "INSERT INTO f SELECT 1 FROM generate_series(1, {ROWS})"
    ));
    server.rows("UPDATE f SET z = 0 WHERE _id = (SELECT max(_id) FROM f)");

    // Act
    let failed = server.outcome("CREATE INDEX f_e ON f ((8 / z))");

    // Assert
    assert_eq!(failed, "22012");
    assert_eq!(server.entries("f").len(), 0);
}
