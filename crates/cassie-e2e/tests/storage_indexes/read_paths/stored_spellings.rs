//! A value is stored and indexed in one form, however its literal spells it.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;
use cassie_runtime::CassieError;

/// A type, a spelling PostgreSQL accepts, and the one it prints.
const SPELLINGS: [(&str, &str, &str); 10] = [
    ("timestamptz", "2026-01-05Z", "2026-01-05 00:00:00+00"),
    (
        "timestamptz",
        "2026-01-05T10:00:00.120Z",
        "2026-01-05 10:00:00.12+00",
    ),
    (
        "timestamptz",
        "2026-01-05 12:00:00+02",
        "2026-01-05 10:00:00+00",
    ),
    ("timetz", "09:05Z", "09:05:00+00"),
    ("interval", "1 hour", "01:00:00"),
    ("inet", "192.168.0.1/32", "192.168.0.1"),
    ("cidr", "10/8", "10.0.0.0/8"),
    ("macaddr", "08-00-2B-01-02-03", "08:00:2b:01:02:03"),
    ("real", "1.10", "1.1"),
    ("numeric(6,2)", "1.1", "1.10"),
];

fn indexed(label: &str, data_type: &str, index: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            &format!("CREATE TABLE stored (id BIGINT PRIMARY KEY, v {data_type})"),
            &format!("CREATE {index} stored_v ON stored (v)"),
        ],
    )
}

#[test]
fn should_find_a_value_by_index_however_it_was_spelled() {
    for (data_type, spelled, printed) in SPELLINGS {
        // Arrange
        let fixture = indexed("stored-spellings-read", data_type, "INDEX");
        let writes = [
            format!("INSERT INTO stored VALUES (1, '{spelled}')"),
            "INSERT INTO stored VALUES (2, NULL)".to_owned(),
            format!("UPDATE stored SET v = '{spelled}' WHERE id = 2"),
            format!("INSERT INTO stored SELECT 3, '{spelled}'"),
        ];
        for sql in &writes {
            fixture.execute(sql).expect(sql);
        }

        // Act
        let found = [spelled, printed].map(|text| {
            fixture.rows(&format!(
                "SELECT id FROM stored WHERE v = '{text}' ORDER BY id"
            ))
        });
        let printed_as = fixture.rows("SELECT DISTINCT v::text FROM stored");

        // Assert
        let all = [1, 2, 3].map(|id| vec![Value::Int64(id)]);
        for (text, found) in [spelled, printed].iter().zip(found) {
            assert_eq!(found, all, "{data_type} '{spelled}' read as '{text}'");
        }
        assert_eq!(printed_as, [[Value::String(printed.to_owned())]]);
    }
}

/// Values that a column with a precision rounds. A constant that is compared
/// with the column keeps its digits.
const ROUNDED: [(&str, &str, &str); 2] = [
    (
        "timestamptz(0)",
        "2026-01-05 10:00:00.6Z",
        "2026-01-05 10:00:01+00",
    ),
    (
        "timestamp(0)",
        "2026-01-05T10:00:00.6",
        "2026-01-05 10:00:01",
    ),
];

#[test]
fn should_find_a_value_that_its_column_rounded() {
    for (data_type, spelled, printed) in ROUNDED {
        // Arrange
        let fixture = indexed("stored-spellings-rounded", data_type, "INDEX");
        fixture
            .execute(&format!("INSERT INTO stored VALUES (1, '{spelled}')"))
            .expect("row");

        // Act
        let found = [spelled, printed]
            .map(|text| fixture.rows(&format!("SELECT id FROM stored WHERE v = '{text}'")));

        // Assert
        assert!(found[0].is_empty(), "{data_type} '{spelled}'");
        assert_eq!(found[1], [[Value::Int64(1)]], "{data_type} '{printed}'");
    }
}

#[test]
fn should_reject_a_second_spelling_of_a_unique_value() {
    for (data_type, spelled, printed) in SPELLINGS.into_iter().chain(ROUNDED) {
        // Arrange
        let fixture = indexed("stored-spellings-unique", data_type, "UNIQUE INDEX");
        fixture
            .execute(&format!("INSERT INTO stored VALUES (1, '{spelled}')"))
            .expect("first spelling");

        // Act
        let second = fixture.error(&format!("INSERT INTO stored VALUES (2, '{printed}')"));
        let upsert = fixture.execute(&format!(
            "INSERT INTO stored VALUES (3, '{printed}') ON CONFLICT (v) DO UPDATE SET id = 30"
        ));

        // Assert
        assert!(
            matches!(second, CassieError::UniqueViolation { .. }),
            "{data_type} '{spelled}': {second}"
        );
        assert!(upsert.is_ok(), "{data_type} '{spelled}': {upsert:?}");
        assert_eq!(
            fixture.rows("SELECT id FROM stored"),
            [[Value::Int64(30)]],
            "{data_type} '{spelled}'"
        );
    }
}

#[test]
fn should_change_every_row_a_range_of_spelled_timestamps_covers() {
    // Arrange
    let fixture = indexed("stored-spellings-range", "timestamptz", "INDEX");
    fixture
        .execute(
            "INSERT INTO stored VALUES (1, '2026-01-05Z'), (2, '2026-01-04Z'), (3, '2026-01-06Z')",
        )
        .expect("rows");

    // Act
    let read = fixture.rows("SELECT id FROM stored WHERE v <= '2026-01-05Z' ORDER BY v");
    fixture
        .execute("DELETE FROM stored WHERE v <= '2026-01-05Z'")
        .expect("delete");

    // Assert
    assert_eq!(read, [[Value::Int64(2)], [Value::Int64(1)]]);
    assert_eq!(fixture.rows("SELECT id FROM stored"), [[Value::Int64(3)]]);
}

#[test]
fn should_find_equal_intervals_written_with_different_fields() {
    // Arrange
    let fixture = indexed("stored-spellings-interval", "interval", "INDEX");
    fixture
        .execute(
            "INSERT INTO stored VALUES (1, '24 hours'), (2, '1 day'), (3, '1 mon'), (4, '30 days')",
        )
        .expect("rows");

    // Act
    let days = fixture.rows("SELECT id FROM stored WHERE v = '1 day' ORDER BY id");
    let months = fixture.rows("SELECT id FROM stored WHERE v = '720 hours' ORDER BY id");
    let listed =
        fixture.rows("SELECT id FROM stored WHERE v IN ('24 hours', '30 days') ORDER BY id");

    // Assert
    assert_eq!(days, [[Value::Int64(1)], [Value::Int64(2)]]);
    assert_eq!(months, [[Value::Int64(3)], [Value::Int64(4)]]);
    assert_eq!(listed.len(), 4);
}

#[test]
fn should_read_assigned_dates_in_the_time_zone_of_the_session() {
    // Arrange
    let fixture = indexed("stored-spellings-zone", "timestamptz", "INDEX");
    for sql in [
        "SET TIME ZONE 'America/New_York'",
        "SET DateStyle = 'ISO, DMY'",
        "INSERT INTO stored VALUES (1, '05/02/2026 10:00')",
        "INSERT INTO stored SELECT 2, '2026-02-05 10:00'",
        "INSERT INTO stored VALUES (3, NULL)",
        "UPDATE stored SET v = '2026-02-05 10:00' WHERE id = 3",
        "INSERT INTO stored VALUES (3, NULL) ON CONFLICT (id) DO UPDATE SET v = '05/02/2026 10:00'",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let found = fixture
        .rows("SELECT id FROM stored WHERE v = TIMESTAMPTZ '2026-02-05 15:00:00+00' ORDER BY id");

    // Assert
    assert_eq!(found, [1, 2, 3].map(|id| vec![Value::Int64(id)]));
}

#[test]
fn should_read_a_default_date_in_the_session_that_declares_it() {
    // Arrange
    let fixture = sql_fixture("stored-spellings-default", &[]);
    for sql in [
        "SET TIME ZONE 'America/New_York'",
        "CREATE TABLE stored (id BIGINT, v TIMESTAMPTZ DEFAULT '2026-01-05 10:00')",
        "SET TIME ZONE 'UTC'",
        "INSERT INTO stored (id) VALUES (1)",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let stored = fixture.rows("SELECT v::text FROM stored");

    // Assert
    assert_eq!(
        stored,
        [[Value::String("2026-01-05 15:00:00+00".to_owned())]]
    );
}

#[test]
fn should_read_the_elements_of_an_assigned_array_in_the_session() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-array",
        &["CREATE TABLE stored (id BIGINT PRIMARY KEY, v TIMESTAMPTZ[], d DATE[])"],
    );
    for sql in [
        "SET TIME ZONE 'America/New_York'",
        "SET DateStyle = 'ISO, DMY'",
        "INSERT INTO stored VALUES (1, '{2026-01-05 10:00}', '{05/02/2026}')",
        "SET TIME ZONE 'UTC'",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Act
    let stored = fixture.rows("SELECT v[1]::text, d[1]::text FROM stored");

    // Assert
    let text = |text: &str| Value::String(text.to_owned());
    assert_eq!(
        stored,
        [[text("2026-01-05 15:00:00+00"), text("2026-02-05")]]
    );
}

#[test]
fn should_compare_a_column_with_a_constant_in_any_spelling() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-shapes",
        &["CREATE TABLE stored (id BIGINT PRIMARY KEY, n INT, v TIMESTAMPTZ, w INTERVAL, t TIMETZ, i INET, c CHAR(5))"],
    );
    fixture
        .execute("INSERT INTO stored VALUES (1, 1, '2026-01-05Z', '24 hours', '09:05Z', '10.0.0.1', 'ab')")
        .expect("row");
    let constants = [
        ("v", "2026-01-05Z"),
        ("w", "1 day"),
        ("t", "09:05Z"),
        ("i", "10.0.0.1/32"),
        ("c", "ab  "),
    ];
    let shapes = [
        "SELECT id FROM stored WHERE {c} = {v}",
        "SELECT id FROM stored WHERE {c} = {v} ORDER BY id",
        "SELECT id FROM stored WHERE {v} = {c} ORDER BY n LIMIT 1",
        "SELECT id FROM stored WHERE {c} IN ({v}) ORDER BY id",
        "SELECT id FROM stored WHERE {c} BETWEEN {v} AND {v} ORDER BY id",
        "SELECT count(*) FROM stored WHERE {c} >= {v} AND {c} <= {v}",
        "SELECT id FROM stored WHERE CASE {c} WHEN {v} THEN true ELSE false END",
    ];

    for (column, constant) in constants {
        for shape in shapes {
            // Act
            let sql = shape
                .replace("{c}", column)
                .replace("{v}", &format!("'{constant}'"));
            let found = fixture.rows(&sql);

            // Assert
            assert_eq!(found, [[Value::Int64(1)]], "{sql}");
        }
    }
}

#[test]
fn should_compare_a_column_with_a_date_as_the_session_reads_it() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-session",
        &["CREATE TABLE stored (id BIGINT PRIMARY KEY, v TIMESTAMPTZ, d DATE)"],
    );
    for sql in [
        "INSERT INTO stored VALUES (1, '2026-02-05 15:00:00+00', '2026-02-05')",
        "SET TIME ZONE 'America/New_York'",
        "SET DateStyle = 'ISO, DMY'",
    ] {
        fixture.execute(sql).expect(sql);
    }
    let filters = [
        "v = '2026-02-05 10:00'",
        "v IN ('05/02/2026 10:00')",
        "v BETWEEN '2026-02-05 10:00' AND '2026-02-05 10:00'",
        "v = ANY('{2026-02-05 10:00}')",
        "d = '05/02/2026'",
        "d IN ('05/02/2026')",
        "d = ANY('{05/02/2026}')",
        "d BETWEEN '01/02/2026' AND '28/02/2026'",
    ];

    for index in [
        "",
        "CREATE INDEX stored_v ON stored (v)",
        "CREATE INDEX stored_d ON stored (d)",
    ] {
        if !index.is_empty() {
            fixture.execute(index).expect(index);
        }
        for filter in filters {
            // Act
            let ids = fixture.rows(&format!("SELECT id FROM stored WHERE {filter} ORDER BY id"));
            let count = fixture.rows(&format!("SELECT count(*) FROM stored WHERE {filter}"));

            // Assert
            assert_eq!(ids, [[Value::Int64(1)]], "{index}; {filter}");
            assert_eq!(count, [[Value::Int64(1)]], "{index}; {filter}");
        }
    }
}

#[test]
fn should_convert_an_assigned_value_in_the_time_zone_of_the_session() {
    // Arrange
    let conversions = [
        ("DATE", "TIMESTAMPTZ", "2026-02-05 05:00:00+00"),
        ("TIMESTAMP", "TIMESTAMPTZ", "2026-02-06 04:30:00+00"),
        ("TIMESTAMPTZ", "DATE", "2026-02-05"),
        ("TIMESTAMPTZ", "TIMESTAMP", "2026-02-05 23:30:00"),
        ("TIMESTAMPTZ", "TIME", "23:30:00"),
        ("TIMESTAMPTZ", "TIMETZ", "23:30:00-05"),
    ];

    for (from, to, expected) in conversions {
        let fixture = sql_fixture(
            "stored-spellings-converted",
            &[
                "SET TIME ZONE 'America/New_York'",
                &format!("CREATE TABLE source (id BIGINT PRIMARY KEY, v {from})"),
                &format!("CREATE TABLE target (id BIGINT PRIMARY KEY, v {to})"),
                "INSERT INTO source VALUES (1, '2026-02-05 23:30')",
            ],
        );

        // Act
        for sql in [
            "INSERT INTO target SELECT 1, v FROM source",
            "INSERT INTO target VALUES (2, (SELECT v FROM source))",
            "INSERT INTO target (id) VALUES (3), (4)",
            "UPDATE target SET v = source.v FROM source WHERE target.id = 3",
            "INSERT INTO target SELECT 4, v FROM source ON CONFLICT (id) DO UPDATE SET v = EXCLUDED.v",
        ] {
            fixture.execute(sql).expect(sql);
        }

        // Assert
        let converted = format!("SELECT count(*) FROM target WHERE v = '{expected}'");
        assert_eq!(
            fixture.rows(&converted),
            [[Value::Int64(4)]],
            "{from} to {to}"
        );
    }
}

#[test]
fn should_find_an_array_element_however_it_was_spelled() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-elements",
        &[
            "CREATE TABLE stored (id BIGINT PRIMARY KEY, v TIMESTAMPTZ[], d DATE[])",
            "INSERT INTO stored VALUES (1, '{2026-01-05Z}', '{2026-1-5}')",
        ],
    );

    for filter in [
        "'2026-01-05T02:00+02' = ANY(v)",
        "'January 5, 2026' = ANY(d)",
    ] {
        // Act
        let found = fixture.rows(&format!("SELECT id FROM stored WHERE {filter}"));

        // Assert
        assert_eq!(found, [[Value::Int64(1)]], "{filter}");
    }
}

#[test]
fn should_compare_arrays_of_dates_however_they_were_built() {
    // Arrange
    for (data_type, first, second) in [
        ("DATE", "2026-01-05", "2026-01-06"),
        ("TIME", "10:00", "11:30:00.5"),
        ("TIMESTAMP", "2026-01-05 10:00", "2026-01-06T11:00"),
        ("TIMESTAMP(3)", "2026-01-05 10:00", "2026-01-06T11:00"),
    ] {
        let fixture = sql_fixture(
            "stored-spellings-date-arrays",
            &[
                &format!("CREATE TABLE stored (id BIGINT PRIMARY KEY, v {data_type}[])"),
                &format!(
                    "INSERT INTO stored VALUES (1, '{{{first},{second}}}'), (2, '{{{first}}}')"
                ),
            ],
        );
        let both = format!("{{{first},{second}}}");

        for (sql, expected) in [
            (format!("SELECT id FROM stored WHERE v = '{both}'"), 1),
            (
                format!("SELECT id FROM stored WHERE v = '{both}'::{data_type}[]"),
                1,
            ),
            (format!("SELECT id FROM stored WHERE v <> '{both}'"), 2),
            (
                format!("SELECT id FROM stored WHERE v = ARRAY['{first}'::{data_type}]"),
                2,
            ),
            (
                format!("SELECT id FROM stored WHERE v @> '{{{second}}}'::{data_type}[]"),
                1,
            ),
            (
                format!("SELECT id FROM stored WHERE v && '{{{second}}}'::{data_type}[]"),
                1,
            ),
            (
                format!("SELECT id FROM stored WHERE v @> ARRAY['{second}'::{data_type}]"),
                1,
            ),
            (
                format!(
                    "SELECT id FROM stored JOIN (SELECT '{both}'::{data_type}[] AS w) o ON v = w"
                ),
                1,
            ),
            (
                format!(
                    "SELECT count(*) FROM (SELECT v FROM stored WHERE id = 1 \
                     UNION SELECT '{both}'::{data_type}[]) u"
                ),
                1,
            ),
        ] {
            // Act
            let found = fixture.rows(&sql);

            // Assert
            assert_eq!(found, [[Value::Int64(expected)]], "{sql}");
        }
    }
}

#[test]
fn should_keep_a_parent_that_a_child_names_with_an_equal_interval() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-parents",
        &[
            "CREATE TABLE parent (k INTERVAL PRIMARY KEY, n BIGINT)",
            "CREATE TABLE child (id BIGINT PRIMARY KEY, k INTERVAL REFERENCES parent(k))",
            "INSERT INTO parent VALUES ('1 day', 1), ('1 mon', 2)",
            "INSERT INTO child VALUES (1, '24 hours'), (2, '30 days')",
        ],
    );

    for sql in [
        "DELETE FROM parent WHERE n = 1",
        "UPDATE parent SET k = '9 days' WHERE n = 2",
    ] {
        // Act
        let refused = fixture.error(sql);

        // Assert
        assert!(
            refused.to_string().contains("foreign key"),
            "{sql}: {refused}"
        );
    }
}

#[test]
fn should_accept_a_new_spelling_of_a_referenced_interval() {
    // Arrange
    let fixture = sql_fixture(
        "stored-spellings-respelled-parent",
        &[
            "CREATE TABLE parent (k INTERVAL PRIMARY KEY)",
            "CREATE TABLE child (id BIGINT PRIMARY KEY, k INTERVAL REFERENCES parent(k))",
            "INSERT INTO parent VALUES ('1 mon')",
            "INSERT INTO child VALUES (1, '1 mon')",
        ],
    );

    // Act
    let updated = fixture.execute("UPDATE parent SET k = '30 days'");

    // Assert
    assert!(updated.is_ok(), "{updated:?}");
}

#[test]
fn should_cascade_to_children_that_name_an_equal_key() {
    // Arrange
    for (data_type, key, spelled) in [
        ("INTERVAL", "1 day", "24 hours"),
        ("NUMERIC", "1.0", "1.00"),
    ] {
        let fixture = sql_fixture(
            "stored-spellings-cascade",
            &[
                &format!("CREATE TABLE parent (k {data_type} PRIMARY KEY)"),
                &format!(
                    "CREATE TABLE child (id BIGINT PRIMARY KEY, k {data_type}, \
                     FOREIGN KEY (k) REFERENCES parent(k) ON DELETE CASCADE)"
                ),
                &format!("INSERT INTO parent VALUES ('{key}')"),
                &format!("INSERT INTO child VALUES (1, '{spelled}')"),
            ],
        );

        // Act
        fixture.execute("DELETE FROM parent").expect("delete");

        // Assert
        assert_eq!(
            fixture.rows("SELECT count(*) FROM child"),
            [[Value::Int64(0)]],
            "{data_type}"
        );
    }
}
