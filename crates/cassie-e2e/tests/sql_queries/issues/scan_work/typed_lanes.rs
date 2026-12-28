use super::{sql_fixture, SqlFixture, Value};

/// A table of 600 rows whose column `v` has the given type and values.
fn typed_table(fixture: &SqlFixture, name: &str, data_type: &str, value: &str) {
    for sql in [
        format!("CREATE TABLE {name} (grp INTEGER, v {data_type}, other INTEGER)"),
        format!("INSERT INTO {name} SELECT x % 3, {value}, x FROM generate_series(1, 600) s(x)"),
    ] {
        fixture.execute(&sql).expect("typed table");
    }
}

/// How many decoded columns five scans of `name` leave in the lane cache, which
/// only holds values that were decoded into typed lanes.
fn lane_fills(fixture: &SqlFixture, name: &str) -> u64 {
    let fills = || {
        fixture.cassie.metrics()["storage"]["lane_cache"]["fills"]
            .as_u64()
            .expect("lane cache fills")
    };
    let before = fills();
    for bound in 0..5 {
        let rows = fixture.rows(&format!(
            "SELECT grp, count(v) FROM {name} WHERE grp >= -{bound} GROUP BY grp ORDER BY grp"
        ));
        assert_eq!(
            rows,
            [0, 1, 2].map(|group| vec![Value::Int64(group), Value::Int64(200)]),
            "{name}"
        );
    }
    fills() - before
}

/// Refs #1870.
#[test]
fn should_decode_each_scalar_column_type_into_typed_lanes() {
    // Arrange
    let fixture = sql_fixture("typed-lane-types", &[]);
    let types = [
        ("INTEGER", "x"),
        ("DOUBLE PRECISION", "x"),
        ("REAL", "x"),
        ("NUMERIC(12,2)", "x"),
        ("VARCHAR(10)", "'v' || x"),
        ("CHAR(6)", "'v' || x"),
        (
            "UUID",
            "('00000000-0000-0000-0000-' || lpad(x::text, 12, '0'))::uuid",
        ),
        ("TIME", "TIME '00:00' + x * INTERVAL '1 second'"),
        (
            "TIMESTAMP",
            "TIMESTAMP '2026-01-01' + x * INTERVAL '1 second'",
        ),
        (
            "TIMESTAMPTZ",
            "TIMESTAMPTZ '2026-01-01 00:00+00' + x * INTERVAL '1 second'",
        ),
    ];
    let names = (0..types.len())
        .map(|index| format!("typed_{index}"))
        .collect::<Vec<_>>();
    for (name, (data_type, value)) in names.iter().zip(types) {
        typed_table(&fixture, name, data_type, value);
    }

    // Act
    let fills = names
        .iter()
        .map(|name| lane_fills(&fixture, name))
        .collect::<Vec<_>>();

    // Assert
    let declined = types
        .iter()
        .zip(fills)
        .filter(|(_, fills)| *fills == 0)
        .map(|((data_type, _), _)| *data_type)
        .collect::<Vec<_>>();
    assert!(declined.is_empty(), "read as documents: {declined:?}");
}

/// Refs #1870.
#[test]
fn should_keep_typed_lanes_after_schema_changes_as_well_as_for_omitted_columns() {
    // Arrange
    let fixture = sql_fixture("typed-lane-history", &[]);
    let histories = [
        (
            "dropped_column",
            "ALTER TABLE dropped_column DROP COLUMN other",
        ),
        (
            "renamed_column",
            "ALTER TABLE renamed_column RENAME COLUMN other TO renamed",
        ),
        (
            "added_column",
            "ALTER TABLE added_column ADD COLUMN later INTEGER",
        ),
    ];
    for (name, change) in histories {
        typed_table(&fixture, name, "INTEGER", "x");
        fixture.execute(change).expect("schema change");
    }
    for sql in [
        "CREATE TABLE omitted_column (grp INTEGER, v INTEGER, other INTEGER)",
        "INSERT INTO omitted_column (grp, v) SELECT x % 3, x FROM generate_series(1, 600) s(x)",
    ] {
        fixture.execute(sql).expect("sparse rows");
    }
    let names = [
        "dropped_column",
        "renamed_column",
        "added_column",
        "omitted_column",
    ];

    // Act
    let fills = names.map(|name| lane_fills(&fixture, name));

    // Assert
    let declined = names
        .iter()
        .zip(fills)
        .filter(|(_, fills)| *fills == 0)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();
    assert!(declined.is_empty(), "read as documents: {declined:?}");
}
