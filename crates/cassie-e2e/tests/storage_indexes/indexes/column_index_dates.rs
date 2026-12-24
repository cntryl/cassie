//! A column index must not change which rows a range of dates selects, also for
//! years before 1 and after 9999, whose text does not sort by time (#2088).

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use crate::support_sql as support;

const DATES: [&str; 10] = [
    "'2026-01-05'",
    "'0044-03-15 BC'",
    "'-infinity'",
    "NULL",
    "'10000-01-01'",
    "'1969-07-20'",
    "'infinity'",
    "'12000-02-29'",
    "'0001-12-31 BC'",
    "'0999-05-05'",
];

const TIMESTAMPS: [&str; 10] = [
    "'2026-01-05 10:00:00'",
    "'0044-03-15 10:00:00 BC'",
    "'-infinity'",
    "NULL",
    "'10000-01-01 00:00:00'",
    "'1969-07-20 20:17:00.5'",
    "'infinity'",
    "'12000-02-29 10:00:00'",
    "'0001-12-31 23:59:59 BC'",
    "'0999-05-05 00:00:00'",
];

const BOUNDS: [&str; 7] = [
    "-infinity",
    "0044-03-15 BC",
    "0001-01-01",
    "2000-01-01",
    "9999-12-31",
    "10000-01-01",
    "infinity",
];

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str, params: &[Value]) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, params.to_vec())
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn summary_scans(cassie: &Cassie) -> u64 {
    cassie.metrics()["aggregate_acceleration"]["scans"]
        .as_u64()
        .unwrap_or_default()
}

/// Creates `plain` and `indexed` with the same rows; only `indexed` has a
/// column index, in segments of one row.
fn with_tables(data_type: &str, values: &[&str], test: impl FnOnce(&Cassie, &CassieSession)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = support::new_in_memory_cassie().expect("create Cassie");
        let session = cassie.create_session("tester", None);
        for table in ["plain", "indexed"] {
            run(
                &cassie,
                &session,
                &format!("CREATE TABLE {table} (v {data_type})"),
            );
            for value in values {
                run(
                    &cassie,
                    &session,
                    &format!("INSERT INTO {table} VALUES ({value})"),
                );
            }
        }
        run(
            &cassie,
            &session,
            "CREATE INDEX indexed_v ON indexed USING column (v) WITH (segment_size = 1)",
        );
        test(&cassie, &session);
    });
}

/// Every comparison and range over `bounds`, as filters on `v`.
fn filters(bounds: &[String]) -> Vec<String> {
    let mut filters = vec!["v IS NULL".to_owned(), "v IS NOT NULL".to_owned()];
    for bound in bounds {
        for op in ["<", "<=", ">", ">=", "="] {
            filters.push(format!("v {op} '{bound}'"));
        }
    }
    for pair in bounds.windows(3) {
        let (low, high) = (&pair[0], &pair[2]);
        filters.push(format!("v BETWEEN '{low}' AND '{high}'"));
        filters.push(format!("v > '{low}' AND v < '{high}'"));
        filters.push(format!("v >= '{low}' AND v < '{high}'"));
        filters.push(format!("v > '{low}' AND v <= '{high}'"));
    }
    filters
}

/// The filters that select other rows from `indexed` than from `plain`.
fn differing_filters(cassie: &Cassie, session: &CassieSession, filters: &[String]) -> Vec<String> {
    filters
        .iter()
        .filter(|filter| {
            let select = |table: &str| {
                let sql = format!("SELECT v FROM {table} WHERE {filter} ORDER BY v");
                rows(cassie, session, &sql, &[])
            };
            select("indexed") != select("plain")
        })
        .cloned()
        .collect()
}

/// `bounds` with a time of day, which the infinities do not have.
fn timed_bounds(zone: &str) -> Vec<String> {
    BOUNDS
        .iter()
        .map(|bound| match bound.strip_suffix(" BC") {
            _ if bound.ends_with("infinity") => (*bound).to_owned(),
            Some(date) => format!("{date} 10:00:00{zone} BC"),
            None => format!("{bound} 10:00:00{zone}"),
        })
        .collect()
}

fn texts(values: &[&str]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::String((*value).to_owned())])
        .collect()
}

#[test]
fn should_select_the_same_dates_with_a_column_index() {
    // Arrange
    with_tables("DATE", &DATES, |cassie, session| {
        let bounds = BOUNDS.map(str::to_owned);

        // Act
        let differing = differing_filters(cassie, session, &filters(&bounds));
        let late = rows(
            cassie,
            session,
            "SELECT v FROM indexed WHERE v > '9999-12-31' ORDER BY v",
            &[],
        );
        let early = rows(
            cassie,
            session,
            "SELECT v FROM indexed WHERE v < $1 ORDER BY v",
            &[Value::String("0001-01-01".to_owned())],
        );

        // Assert: the named rows are those of PostgreSQL 18.6.
        assert_eq!(differing, Vec::<String>::new());
        assert_eq!(late, texts(&["10000-01-01", "12000-02-29", "infinity"]));
        assert_eq!(
            early,
            texts(&["-infinity", "0044-03-15 BC", "0001-12-31 BC"])
        );
    });
}

#[test]
fn should_select_the_same_timestamps_with_a_column_index() {
    // Arrange
    with_tables("TIMESTAMP", &TIMESTAMPS, |cassie, session| {
        let filters = filters(&timed_bounds(""));

        // Act
        let differing = differing_filters(cassie, session, &filters);

        // Assert
        assert_eq!(differing, Vec::<String>::new());
    });
}

#[test]
fn should_select_the_same_instants_with_a_column_index() {
    // Arrange
    with_tables("TIMESTAMPTZ", &TIMESTAMPS, |cassie, session| {
        let filters = filters(&timed_bounds("+00"));

        // Act
        let differing = differing_filters(cassie, session, &filters);

        // Assert
        assert_eq!(differing, Vec::<String>::new());
    });
}

#[test]
fn should_select_the_same_dates_after_indexed_rows_change() {
    // Arrange
    with_tables("DATE", &DATES, |cassie, session| {
        for table in ["plain", "indexed"] {
            for change in [
                "INSERT INTO {t} VALUES ('20000-06-01'), ('0100-01-01 BC')",
                "UPDATE {t} SET v = '30000-01-01' WHERE v = '1969-07-20'",
                "UPDATE {t} SET v = '0500-01-01 BC' WHERE v = '2026-01-05'",
                "DELETE FROM {t} WHERE v = '12000-02-29'",
            ] {
                run(cassie, session, &change.replace("{t}", table));
            }
        }
        let bounds = BOUNDS.map(str::to_owned);

        // Act
        let differing = differing_filters(cassie, session, &filters(&bounds));

        // Assert
        assert_eq!(differing, Vec::<String>::new());
    });
}

#[test]
fn should_answer_date_extremes_from_column_summaries() {
    // Arrange
    let cases: [(&str, [&str; 5]); 2] = [
        (
            "DATE",
            [
                "'2026-01-05'",
                "'0044-03-15 BC'",
                "NULL",
                "'10000-01-01'",
                "'0001-12-31 BC'",
            ],
        ),
        (
            "TIMESTAMP",
            [
                "'2026-01-05 10:00:00'",
                "'0044-03-15 10:00:00 BC'",
                "NULL",
                "'10000-01-01 00:00:00'",
                "'0001-12-31 23:59:59 BC'",
            ],
        ),
    ];
    for (data_type, values) in cases {
        with_tables(data_type, &values, |cassie, session| {
            let expected = rows(cassie, session, "SELECT MIN(v), MAX(v) FROM plain", &[]);
            let scanned = summary_scans(cassie);

            // Act
            let answered = rows(cassie, session, "SELECT MIN(v), MAX(v) FROM indexed", &[]);

            // Assert
            assert_eq!(answered, expected, "{data_type}");
            assert_eq!(summary_scans(cassie) - scanned, 1, "{data_type}");
        });
    }
}
