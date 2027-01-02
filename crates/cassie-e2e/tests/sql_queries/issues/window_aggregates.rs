//! Open issues about aggregates as window functions: each test shows the right
//! answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2317.
#[test]
fn should_show_an_extreme_or_mean_of_all_rows_beside_each_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT)",
        "INSERT INTO a VALUES (1), (2), (3), (NULL)",
    ]);
    let script = [
        sql("SELECT id, max(id) OVER () FROM a ORDER BY id")
            .returns(&["1|3", "2|3", "3|3", "NULL|3"])
            .types(&[23, 23]),
        sql("SELECT id, min(id) OVER (), avg(id) OVER () FROM a ORDER BY id").returns(&[
            "1|1|2.0000000000000000",
            "2|1|2.0000000000000000",
            "3|1|2.0000000000000000",
            "NULL|1|2.0000000000000000",
        ]),
        sql(
            "SELECT id, max(id) OVER (PARTITION BY id > 1) FROM a WHERE id IS NOT NULL \
             ORDER BY id",
        )
        .returns(&["1|1", "2|3", "3|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2317.
#[test]
fn should_show_other_aggregates_of_all_rows_beside_each_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT)",
        "INSERT INTO a VALUES (1), (2), (3), (NULL)",
    ]);
    let script = [
        sql("SELECT id, sum(id) OVER (), count(id) OVER (), count(*) OVER () FROM a ORDER BY id")
            .returns(&["1|6|3|4", "2|6|3|4", "3|6|3|4", "NULL|6|3|4"]),
        sql(
            "SELECT id, bool_and(id > 0) OVER (), bool_or(id > 2) OVER (), array_agg(id) \
             OVER (), string_agg(id::text, ',') OVER () FROM a WHERE id IS NOT NULL \
             ORDER BY id",
        )
        .returns(&[
            "1|t|t|{1,2,3}|1,2,3",
            "2|t|t|{1,2,3}|1,2,3",
            "3|t|t|{1,2,3}|1,2,3",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2495.
#[test]
fn should_compute_running_as_well_as_partitioned_extremes_as_well_as_means() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ty (id INT PRIMARY KEY, e TEXT, n INT)",
        "INSERT INTO ty VALUES (1, 'z', 5), (2, 'y', 7), (3, 'z', 1)",
    ]);
    let script = [
        sql(
            "SELECT id, max(n) OVER (ORDER BY id), min(n) OVER (ORDER BY id), avg(n) \
             OVER (ORDER BY id) FROM ty ORDER BY id",
        )
        .returns(&[
            "1|5|5|5.0000000000000000",
            "2|7|5|6.0000000000000000",
            "3|7|1|4.3333333333333333",
        ]),
        sql(
            "SELECT id, avg(n) OVER (PARTITION BY e), max(n) OVER (PARTITION BY e) FROM \
             ty ORDER BY id",
        )
        .returns(&[
            "1|3.0000000000000000|5",
            "2|7.0000000000000000|7",
            "3|3.0000000000000000|5",
        ]),
        sql(
            "SELECT id, min(n) OVER (ORDER BY id ROWS 1 PRECEDING), max(n) OVER (ORDER \
             BY id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM ty ORDER BY id",
        )
        .returns(&["1|5|7", "2|5|7", "3|1|1"]),
        sql("SELECT id, array_agg(n) OVER (ORDER BY id) FROM ty ORDER BY id").returns(&[
            "1|{5}",
            "2|{5,7}",
            "3|{5,7,1}",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2495.
#[test]
fn should_accept_a_numeric_offset_of_a_range_frame() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n3 (id INT PRIMARY KEY, n NUMERIC)",
        "INSERT INTO n3 VALUES (1, 1.5), (2, 2.5), (3, 9)",
    ]);
    let script = [sql(
        "SELECT n, sum(n) OVER (ORDER BY n RANGE BETWEEN 1.5 PRECEDING AND CURRENT \
             ROW) FROM n3 ORDER BY n",
    )
    .returns(&["1.5|1.5", "2.5|4.0", "9|9"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2495.
#[test]
fn should_accept_an_interval_offset_of_a_range_frame() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dk (d DATE, z TIMESTAMPTZ, v INT)",
        "INSERT INTO dk VALUES ('2026-01-01', '2026-01-01 00:00+00', 1), \
             ('2026-01-02', '2026-01-02 00:00+00', 2), ('2026-01-05', '2026-01-05 \
             00:00+00', 4)",
    ]);
    let script = [
        sql(
            "SELECT v, sum(v) OVER (ORDER BY d RANGE BETWEEN INTERVAL '1 day' PRECEDING \
             AND CURRENT ROW) FROM dk ORDER BY v",
        )
        .returns(&["1|1", "2|3", "4|4"]),
        sql(
            "SELECT v, sum(v) OVER (ORDER BY z RANGE BETWEEN INTERVAL '1 day' PRECEDING \
             AND CURRENT ROW) FROM dk ORDER BY v",
        )
        .returns(&["1|1", "2|3", "4|4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2495.
#[test]
fn should_refuse_as_well_as_round_the_other_frame_offsets() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w (id INT, d DATE, f DOUBLE PRECISION)",
        "INSERT INTO w VALUES (1, '2026-01-01', 1.5), (2, '2026-01-02', 2.5), \
             (3, '2026-01-05', 9)",
        "CREATE TABLE edge (id INT, f DOUBLE PRECISION, t TIME)",
        "INSERT INTO edge VALUES (1, 1, '00:10'), (2, 'Infinity', '23:50')",
    ]);
    let count = |frame: &str| format!("SELECT count(*) OVER (ORDER BY {frame}) FROM w ORDER BY id");
    let script = [
        sql(&count("f RANGE BETWEEN 1.0 PRECEDING AND 0.5 FOLLOWING")).returns(&["1", "2", "1"]),
        sql(&count(
            "d DESC RANGE BETWEEN '1 day' PRECEDING AND CURRENT ROW",
        ))
        .returns(&["2", "1", "1"]),
        sql(
            "SELECT count(*) OVER (ORDER BY f RANGE BETWEEN 'Infinity' PRECEDING AND CURRENT ROW), \
             count(*) OVER (ORDER BY t RANGE BETWEEN '1 hour' PRECEDING AND CURRENT ROW) \
             FROM edge ORDER BY id",
        )
        .returns(&["1|1", "2|1"]),
        sql(&count("id ROWS BETWEEN 1.5 PRECEDING AND CURRENT ROW")).returns(&["1", "2", "3"]),
        sql(&count("id RANGE BETWEEN 1.5 PRECEDING AND CURRENT ROW")).fails("0A000"),
        sql(&count("d RANGE BETWEEN 1 PRECEDING AND CURRENT ROW")).fails("0A000"),
        sql(&count(
            "d RANGE BETWEEN INTERVAL '-1 day' PRECEDING AND CURRENT ROW",
        ))
        .fails("22013"),
        sql(&count(
            "id ROWS BETWEEN INTERVAL '1 day' PRECEDING AND CURRENT ROW",
        ))
        .fails("42804"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2891.
#[test]
fn should_move_a_range_frame_in_the_session_time_zone() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE days (id INT, t TIMESTAMPTZ)",
        "INSERT INTO days VALUES (1, '2024-03-09 16:30:00+00'), (2, '2024-03-10 16:00:00+00')",
        "CREATE TABLE months (id INT, t TIMESTAMPTZ)",
        "INSERT INTO months VALUES (1, '2024-02-29 12:00:00+00'), (2, '2024-03-31 02:00:00+00')",
    ]);
    let statements = [
        "SELECT count(*) OVER (ORDER BY t RANGE BETWEEN '1 day' PRECEDING AND CURRENT ROW) \
         FROM days ORDER BY id",
        "SELECT count(*) OVER (ORDER BY t DESC RANGE BETWEEN '1 day' PRECEDING AND CURRENT ROW) \
         FROM days ORDER BY id",
        "SELECT count(*) OVER (ORDER BY t RANGE BETWEEN CURRENT ROW AND '1 day' FOLLOWING) \
         FROM days ORDER BY id",
        "SELECT count(*) OVER (ORDER BY t RANGE BETWEEN '1 month' PRECEDING AND CURRENT ROW) \
         FROM months ORDER BY id",
    ];
    let mut script = vec![sql("SET TIME ZONE 'America/New_York'").completes("SET")];
    // The local day and month before the second row start after the first row.
    script.extend(statements.map(|statement| sql(statement).returns(&["1", "1"])));
    script.push(sql("SET TIME ZONE 'UTC'").completes("SET"));
    script.extend(
        statements
            .into_iter()
            .zip([["1", "2"], ["2", "1"], ["2", "1"], ["1", "2"]])
            .map(|(statement, counts)| sql(statement).returns(&counts)),
    );

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
