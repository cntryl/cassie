//! A condition selects the same rows with and without an index on its column,
//! however its constant is written.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::extended::ExtendedType;
use cassie::types::{SqlArray, Value};

const COMPARISONS: [&str; 6] = ["=", "<", "<=", ">", ">=", "IS NOT DISTINCT FROM"];

struct Column {
    data_type: &'static str,
    values: &'static [&'static str],
    /// Operands written in SQL.
    constants: &'static [&'static str],
    /// Operands sent as parameters: the name of a type and the text of a value.
    parameters: &'static [(&'static str, &'static str)],
}

const NUMBERS: Column = Column {
    data_type: "INTEGER",
    values: &["-7", "0", "1", "6", "7", "7", "8", "77", "2147483647"],
    constants: &[
        "7",
        "-7",
        "7.0",
        "7.5",
        "7::bigint",
        "7.5::numeric",
        "7.5::float8",
        "7.5::real",
        "70 + 7",
        "'7'",
        "'7'::int",
        "abs(-7)",
        "9223372036854775807",
        "NULL",
    ],
    parameters: &[
        ("int", "7"),
        ("float", "7.5"),
        ("float", "7"),
        ("numeric", "7"),
        ("numeric", "7.5"),
        ("real", "7.5"),
        ("null", ""),
    ],
};

const LARGE_NUMBERS: Column = Column {
    data_type: "BIGINT",
    values: &[
        "9007199254740991",
        "9007199254740992",
        "9007199254740993",
        "9007199254740994",
        "9223372036854775807",
        "-9223372036854775808",
        "7",
    ],
    constants: &[
        "9007199254740993",
        "9007199254740993::float8",
        "9007199254740992.0",
        "9007199254740993::numeric",
        "9223372036854775808",
        "7.5",
    ],
    parameters: &[
        ("int", "9007199254740993"),
        ("float", "9007199254740992"),
        ("numeric", "9007199254740993"),
    ],
};

const DOUBLES: Column = Column {
    data_type: "DOUBLE PRECISION",
    values: &["-0", "0", "0.1", "7", "7.5", "8", "-7.5", "1e300", "100"],
    constants: &[
        "0",
        "-0.0",
        "0.1",
        "0.1::real",
        "0.1::numeric",
        "7",
        "7.5",
        "'7.5'",
        "15 / 2.0",
    ],
    parameters: &[
        ("float", "0.1"),
        ("float", "0"),
        ("real", "0.1"),
        ("numeric", "0.1"),
        ("int", "7"),
    ],
};

const REALS: Column = Column {
    data_type: "REAL",
    values: &["-0", "0", "0.1", "7", "7.5", "8", "-7.5", "100"],
    constants: &["0", "0.1", "0.1::real", "0.1::numeric", "7", "7.5"],
    parameters: &[
        ("float", "0.1"),
        ("real", "0.1"),
        ("numeric", "0.1"),
        ("float", "7.5"),
    ],
};

const DECIMALS: Column = Column {
    data_type: "NUMERIC(10,2)",
    values: &[
        "0",
        "7",
        "7.00",
        "7.50",
        "12.50",
        "12.51",
        "-7.5",
        "99999999.99",
    ],
    constants: &[
        "7",
        "7.0",
        "7.5",
        "12.505",
        "12.505::numeric",
        "7.5::float8",
        "7 + 0.5",
    ],
    parameters: &[
        ("numeric", "7.5"),
        ("numeric", "12.505"),
        ("int", "7"),
        ("float", "12.5"),
    ],
};

const TEXTS: Column = Column {
    data_type: "TEXT",
    values: &[
        "''",
        "'a'",
        "'ab'",
        "'abc'",
        "'ab%'",
        "'ab_c'",
        "'AB'",
        "'b'",
        "'2024-01-01'",
    ],
    constants: &[
        "'ab'",
        "'a' || 'b'",
        "lower('AB')",
        "'2024-01-01'",
        "''",
        "7::text",
    ],
    parameters: &[("text", "ab"), ("text", "2024-01-01")],
};

const IDS: Column = Column {
    data_type: "UUID",
    values: &[
        "'00000000-0000-4000-8000-000000000000'",
        "'77777777-0000-4000-8000-000000000007'",
        "'abcdef00-0000-0000-0000-000000000001'",
        "'ffffffff-0000-4000-8000-00000000000f'",
    ],
    constants: &[
        "'abcdef00-0000-0000-0000-000000000001'",
        "'ABCDEF00-0000-0000-0000-000000000001'",
        "'abcdef00-0000-0000-0000-000000000001'::uuid",
        "'{abcdef00-0000-0000-0000-000000000001}'",
    ],
    parameters: &[
        ("text", "abcdef00-0000-0000-0000-000000000001"),
        ("text", "ABCDEF00-0000-0000-0000-000000000001"),
    ],
};

const DATES: Column = Column {
    data_type: "DATE",
    values: &[
        "'2023-12-31'",
        "'2024-01-01'",
        "'2024-01-02'",
        "'2024-02-29'",
        "'0044-03-15 BC'",
        "'0043-03-15 BC'",
        "'0001-01-01'",
        "'9999-12-31'",
        "'10000-01-01'",
        "'infinity'",
        "'-infinity'",
    ],
    constants: &[
        "'2024-01-01'",
        "'2024-01-01'::date",
        "'2024-01-01 12:00'::timestamp",
        "'2024-01-01 00:00'::timestamp",
        "'2024-01-01 12:00+00'::timestamptz",
        "'2024-01-01'::date + 1",
        "'0044-03-15 BC'",
        "'10000-01-01'",
        "'infinity'",
        "date_trunc('month', '2024-01-02'::timestamp)",
    ],
    parameters: &[
        ("date", "2024-01-01"),
        ("date", "10000-01-01"),
        ("date", "0044-03-15 BC"),
        ("timestamp", "2024-01-01 12:00"),
        ("timestamptz", "2024-01-01 12:00+00"),
        ("text", "2024-01-01"),
    ],
};

const TIMESTAMPS: Column = Column {
    data_type: "TIMESTAMP",
    values: &[
        "'2024-01-01 00:00'",
        "'2024-01-01 00:00:00.000001'",
        "'2024-01-01 12:00'",
        "'2023-12-31 23:59:59.999999'",
        "'2024-01-02 00:00'",
        "'0044-03-15 12:00 BC'",
        "'10000-01-01 00:00'",
        "'infinity'",
        "'-infinity'",
    ],
    constants: &[
        "'2024-01-01 12:00'",
        "'2024-01-01'::date",
        "'2024-01-01 12:00+00'::timestamptz",
        "'2024-01-01'::timestamp + interval '12 hours'",
        "'10000-01-01'",
        "'0044-03-15 12:00 BC'",
    ],
    parameters: &[
        ("timestamp", "2024-01-01 12:00"),
        ("timestamp", "10000-01-01"),
        ("timestamptz", "2024-01-01 12:00+00"),
        ("date", "2024-01-01"),
    ],
};

const INSTANTS: Column = Column {
    data_type: "TIMESTAMPTZ",
    values: &[
        "'2024-01-01 00:00+00'",
        "'2024-01-01 02:00+02'",
        "'2024-01-01 12:00+00'",
        "'2024-01-01 23:00-05'",
        "'2024-01-02 00:00+00'",
        "'0044-03-15 12:00+00 BC'",
        "'10000-01-01 00:00+00'",
        "'infinity'",
        "'-infinity'",
    ],
    constants: &[
        "'2024-01-01 12:00+00'",
        "'2024-01-01 14:00+02'",
        "'2024-01-01'::date",
        "'2024-01-01 12:00'::timestamp",
        "'10000-01-01 00:00+00'",
        "'2024-01-01 11:00+00'::timestamptz + interval '1 hour'",
        "now() - interval '1 day'",
    ],
    parameters: &[
        ("timestamptz", "2024-01-01 12:00+00"),
        ("timestamp", "2024-01-01 12:00"),
        ("date", "2024-01-01"),
    ],
};

const TIMES: Column = Column {
    data_type: "TIME",
    values: &[
        "'00:00'",
        "'09:30'",
        "'12:00'",
        "'12:00:00.5'",
        "'23:59:59.999999'",
        "'24:00'",
    ],
    constants: &[
        "'12:00'",
        "'12:00'::time",
        "'11:00'::time + interval '1 hour'",
    ],
    parameters: &[("time", "12:00")],
};

const BYTES: Column = Column {
    data_type: "BYTEA",
    values: &["'\\x'", "'\\x00'", "'\\xab'", "'\\xAB01'", "'\\xff'"],
    constants: &["'\\xab01'", "'\\xAB'", "'\\xab01'::bytea"],
    parameters: &[("text", "\\xab01")],
};

fn parameter(kind: &str, text: &str) -> Value {
    let typed = |kind: ExtendedType| Value::Typed(kind.parse_text(text).unwrap());
    match kind {
        "null" => Value::Null,
        "int" => Value::Int64(text.parse().unwrap()),
        "float" => Value::Float64(text.parse().unwrap()),
        "text" => Value::String(text.to_owned()),
        "numeric" => typed(ExtendedType::Numeric(None)),
        "real" => typed(ExtendedType::Real),
        "date" => typed(ExtendedType::Date),
        "time" => typed(ExtendedType::Time { precision: None }),
        "timestamp" => typed(ExtendedType::Timestamp { precision: None }),
        "timestamptz" => typed(ExtendedType::TimestampTz { precision: None }),
        other => panic!("no parameter of type {other}"),
    }
}

/// `plain` and `keyed` with the same rows. Only `keyed` has an index.
fn tables(fixture: &SqlFixture, column: &Column) {
    for table in ["plain", "keyed"] {
        let rows = column
            .values
            .iter()
            .chain(&["NULL"])
            .enumerate()
            .map(|(id, value)| format!("({id}, {value})"))
            .collect::<Vec<_>>()
            .join(", ");
        for sql in [
            format!(
                "CREATE TABLE {table} (id INTEGER NOT NULL, v {})",
                column.data_type
            ),
            format!("INSERT INTO {table} VALUES {rows}"),
        ] {
            fixture.execute(&sql).unwrap();
        }
    }
    fixture
        .execute("CREATE INDEX keyed_v ON keyed (v)")
        .unwrap();
}

/// The ids, sorted, or that the statement fails.
fn selected(
    fixture: &SqlFixture,
    table: &str,
    condition: &str,
    params: &[Value],
) -> Option<Vec<i64>> {
    // This reads whole rows, for which an index pays in a small table too.
    let sql = format!("SELECT DISTINCT id FROM {table} WHERE {condition}");
    let result = fixture
        .cassie
        .execute_sql(&fixture.session, &sql, params.to_vec())
        .ok()?;
    let mut ids = result
        .rows()
        .iter()
        .map(|row| match row[0] {
            Value::Int64(id) => id,
            ref other => panic!("{other:?} is no id"),
        })
        .collect::<Vec<_>>();
    ids.sort_unstable();
    Some(ids)
}

fn named_reads(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["read_paths"]["index_candidate_reads"]
        .as_u64()
        .unwrap()
}

/// The conditions that select other rows with the index, and how many of all
/// conditions used it.
fn disagreements(fixture: &SqlFixture, conditions: &[(String, Vec<Value>)]) -> (Vec<String>, u64) {
    let before = named_reads(fixture);
    let different = conditions
        .iter()
        .filter(|(condition, params)| {
            selected(fixture, "plain", condition, params)
                != selected(fixture, "keyed", condition, params)
        })
        .map(|(condition, params)| format!("{condition} {params:?}"))
        .collect();
    (different, named_reads(fixture) - before)
}

fn comparisons(column: &Column) -> Vec<(String, Vec<Value>)> {
    let mut conditions = Vec::new();
    for comparison in COMPARISONS {
        for constant in column.constants {
            conditions.push((format!("v {comparison} {constant}"), Vec::new()));
            conditions.push((format!("{constant} {comparison} v"), Vec::new()));
            conditions.push((format!("v {comparison} {constant} AND id > 1"), Vec::new()));
        }
        for (kind, text) in column.parameters {
            conditions.push((format!("v {comparison} $1"), vec![parameter(kind, text)]));
            conditions.push((format!("$1 {comparison} v"), vec![parameter(kind, text)]));
        }
    }
    let (first, second) = (column.constants[0], column.constants[1]);
    for condition in [
        format!("v IN ({first}, {second})"),
        format!("v IN ({first}, NULL)"),
        format!("v NOT IN ({first}, {second})"),
        format!("v = ANY(ARRAY[{first}, {second}])"),
        format!("v <> ALL(ARRAY[{first}, {second}])"),
        format!("v BETWEEN {first} AND {second}"),
        format!("v BETWEEN {second} AND {first}"),
        format!("v NOT BETWEEN {first} AND {second}"),
        format!("v = {first} OR v = {second}"),
        format!("v = {first} OR id = 3"),
        format!("(v, id) > ({first}, 4)"),
        format!("(v, id) <= ({first}, 4)"),
        format!("(v, id) = ({first}, 4)"),
        format!("(v, id) <> ({first}, 4)"),
        format!("({first}, 4) < (v, id)"),
        format!("NOT v = {first}"),
        format!("v IS DISTINCT FROM {first}"),
        "v IS NULL".to_owned(),
    ] {
        conditions.push((condition, Vec::new()));
    }
    conditions
}

fn check(label: &str, column: &Column) -> (Vec<String>, bool) {
    let fixture = sql_fixture(label, &[]);
    tables(&fixture, column);
    let conditions = comparisons(column);
    let (different, by_index) = disagreements(&fixture, &conditions);
    // Most conditions on each type name rows, or this compares two scans.
    (different, by_index * 2 > conditions.len() as u64)
}

macro_rules! should_select_the_same_rows {
    ($($name:ident: $column:expr;)*) => {$(
        #[test]
        fn $name() {
            // Arrange
            let column = $column;

            // Act
            let (different, uses_the_index) = check(stringify!($name), &column);

            // Assert
            assert_eq!(different, Vec::<String>::new());
            assert!(uses_the_index);
        }
    )*};
}

should_select_the_same_rows! {
    should_compare_indexed_integers_as_a_scan_does: NUMBERS;
    should_compare_indexed_large_integers_as_a_scan_does: LARGE_NUMBERS;
    should_compare_indexed_doubles_as_a_scan_does: DOUBLES;
    should_compare_indexed_reals_as_a_scan_does: REALS;
    should_compare_indexed_decimals_as_a_scan_does: DECIMALS;
    should_compare_indexed_text_as_a_scan_does: TEXTS;
    should_compare_indexed_uuids_as_a_scan_does: IDS;
    should_compare_indexed_dates_as_a_scan_does: DATES;
    should_compare_indexed_timestamps_as_a_scan_does: TIMESTAMPS;
    should_compare_indexed_instants_as_a_scan_does: INSTANTS;
    should_compare_indexed_times_as_a_scan_does: TIMES;
    should_compare_indexed_bytes_as_a_scan_does: BYTES;
}

#[test]
fn should_match_indexed_text_patterns_as_a_scan_does() {
    // Arrange
    let fixture = sql_fixture("indexed_patterns", &[]);
    tables(&fixture, &TEXTS);
    let conditions = [
        "v LIKE 'ab%'",
        "v LIKE 'ab'",
        "v LIKE 'ab\\%'",
        "v LIKE 'ab\\%%'",
        "v LIKE 'ab_c'",
        "v LIKE 'ab!_c' ESCAPE '!'",
        "v LIKE '%b'",
        "v LIKE ''",
        "v LIKE '_b'",
        "v ILIKE 'ab%'",
        "v NOT LIKE 'ab%'",
        "v LIKE 'a' || '%'",
        "v LIKE NULL",
        "v ~ '^ab'",
        "'ab' LIKE v",
        "v LIKE 'ab%' AND id > 2",
    ]
    .map(|condition| (condition.to_owned(), Vec::new()));

    // Act
    let (different, by_index) = disagreements(&fixture, &conditions);

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert!(by_index >= 8, "{by_index} patterns used the index");
}

#[test]
fn should_test_an_indexed_boolean_as_a_scan_does() {
    // Arrange
    let fixture = sql_fixture("indexed_booleans", &[]);
    let column = Column {
        data_type: "BOOLEAN",
        values: &["TRUE", "FALSE", "TRUE"],
        constants: &[],
        parameters: &[],
    };
    tables(&fixture, &column);
    let conditions = [
        "v",
        "NOT v",
        "v = TRUE",
        "v IS TRUE",
        "v IS FALSE",
        "v IS NOT TRUE",
        "v IS UNKNOWN",
        "v = (1 = 1)",
        "v AND id > 0",
        "v OR id = 1",
        "v < TRUE",
        "v IN (TRUE, NULL)",
    ]
    .map(|condition| (condition.to_owned(), Vec::new()));

    // Act
    let (different, by_index) = disagreements(&fixture, &conditions);

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert!(by_index >= 7, "{by_index} conditions used the index");
}

#[test]
fn should_find_indexed_array_members_as_a_scan_does() {
    // Arrange
    let fixture = sql_fixture("indexed_array_members", &[]);
    tables(&fixture, &NUMBERS);
    let integers = |values: &[Option<i64>]| {
        let values = values
            .iter()
            .map(|value| value.map_or(Value::Null, Value::Int64));
        vec![Value::Array(
            SqlArray::from_elements(values.collect()).unwrap(),
        )]
    };
    let conditions = [
        ("v = ANY($1)", integers(&[Some(1), Some(7)])),
        ("v = ANY($1)", integers(&[Some(1), None])),
        ("v = ANY($1)", integers(&[])),
        ("v = ANY('{1,7}')", Vec::new()),
        ("v = ANY('{1,7}'::int[])", Vec::new()),
        ("v = ANY(ARRAY[7.0, 7.5])", Vec::new()),
        ("v = ANY(NULL)", Vec::new()),
        ("v = ALL($1)", integers(&[Some(7), Some(7)])),
        ("v < ANY($1)", integers(&[Some(1), Some(7)])),
    ]
    .map(|(condition, params)| (condition.to_owned(), params));

    // Act
    let (different, by_index) = disagreements(&fixture, &conditions);

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert!(by_index >= 5, "{by_index} conditions used the index");
}

#[test]
fn should_read_zoned_constants_in_the_time_zone_of_the_session() {
    // Arrange
    let fixture = sql_fixture("indexed_zones", &[]);
    tables(&fixture, &INSTANTS);
    fixture
        .execute("SET TIME ZONE 'Pacific/Kiritimati'")
        .unwrap();
    let conditions = COMPARISONS
        .iter()
        .flat_map(|comparison| {
            [
                "'2024-01-02 02:00'",
                "'2024-01-02 02:00'::timestamp",
                "'2024-01-02'::date",
                "'2024-01-02'",
            ]
            .map(|constant| (format!("v {comparison} {constant}"), Vec::new()))
        })
        .collect::<Vec<_>>();

    // Act
    let (different, by_index) = disagreements(&fixture, &conditions);
    let at_noon_utc = selected(&fixture, "keyed", "v = '2024-01-02 02:00'", &[]);

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert_eq!(at_noon_utc, Some(vec![2]));
    assert!(by_index > 0);
}

#[test]
fn should_include_the_rows_a_transaction_has_changed() {
    // Arrange
    let fixture = sql_fixture("indexed_conditions_staged", &[]);
    tables(&fixture, &NUMBERS);
    fixture.execute("BEGIN").unwrap();
    for table in ["plain", "keyed"] {
        for change in [
            format!("INSERT INTO {table} VALUES (100, 7), (101, 9)"),
            format!("UPDATE {table} SET v = 7 WHERE id = 0"),
            format!("UPDATE {table} SET v = 70 WHERE id = 4"),
            format!("DELETE FROM {table} WHERE id = 5"),
        ] {
            fixture.execute(&change).unwrap();
        }
    }
    let conditions = comparisons(&NUMBERS);

    // Act
    let (different, by_index) = disagreements(&fixture, &conditions);
    let sevens = selected(&fixture, "keyed", "v = 7", &[]);

    // Assert
    assert_eq!(different, Vec::<String>::new());
    assert_eq!(sevens, Some(vec![0, 100]));
    assert!(by_index > 0);
}

#[test]
fn should_order_dates_by_time_from_an_index() {
    // Arrange
    let fixtures = [
        ("dates", DATES),
        ("timestamps", TIMESTAMPS),
        ("instants", INSTANTS),
    ]
    .map(|(label, column)| {
        let fixture = sql_fixture(&format!("ordered_{label}"), &[]);
        tables(&fixture, &column);
        fixture
    });
    let ordered = |fixture: &SqlFixture, table: &str, direction: &str| {
        fixture.rows(&format!(
            "SELECT v FROM {table} WHERE v IS NOT NULL ORDER BY v {direction} LIMIT 20"
        ))
    };

    // Act
    let orders = fixtures.each_ref().map(|fixture| {
        ["ASC", "DESC"].map(|direction| {
            (
                ordered(fixture, "plain", direction),
                ordered(fixture, "keyed", direction),
            )
        })
    });

    // Assert
    for (plain, keyed) in orders.into_iter().flatten() {
        assert!(plain.len() > 5);
        assert_eq!(plain, keyed);
    }
}
