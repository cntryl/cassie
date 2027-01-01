use super::super::super::{constants, filter_batches, ControlledFilter};
use crate::catalog::{FunctionArgMeta, FunctionMeta, Volatility};
use crate::executor::batch::BatchRow;
use crate::types::extended::ExtendedType;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use std::collections::HashMap;

fn typed(kind: &ExtendedType, text: &str) -> Value {
    Value::Typed(kind.parse_text(text).expect("typed value"))
}

/// Rows around the constants of the filters, and one of only NULL.
fn rows() -> Vec<BatchRow> {
    let numeric = ExtendedType::Numeric(None);
    let mut rows = [
        ("1993-12-31", "0.04", 1),
        ("1994-01-01", "0.05", 2),
        ("1994-06-01", "0.0500", 3),
        ("1994-12-31", "0.07", 4),
        ("1995-01-01", "NaN", 5),
    ]
    .map(|(day, rate, id)| {
        BatchRow::new(vec![
            ("day".into(), typed(&ExtendedType::Date, day)),
            ("rate".into(), typed(&numeric, rate)),
            ("id".into(), Value::Int64(id)),
        ])
    })
    .to_vec();
    rows.push(BatchRow::new(
        ["day", "rate", "id"]
            .map(|name| (name.into(), Value::Null))
            .to_vec(),
    ));
    rows
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    )
}

fn ids(rows: &[BatchRow]) -> Vec<Option<Value>> {
    rows.iter().map(|row| row.get("id").cloned()).collect()
}

/// Refs #2768.
#[test]
fn should_filter_batches_like_single_rows_when_constants_are_fixed() {
    // Arrange
    let filters = [
        "day >= date '1994-01-01' AND day < date '1995-01-01'",
        "date '1994-01-01' <= day",
        "day BETWEEN date '1994-01-01' AND date '1994-12-31'",
        "day NOT BETWEEN date '1994-01-01' AND date '1994-12-31'",
        "day BETWEEN SYMMETRIC date '1994-12-31' AND date '1994-01-01'",
        "day = timestamp '1994-06-01 00:00:00'",
        "rate BETWEEN 0.05 AND 0.07",
        "rate = 0.05 OR rate > 0.07",
        "rate <> CAST('0.05' AS numeric) AND id < $1",
        "day > date '1994-01-01' OR id = $1",
        "day > date '1994-01-01' OR id = $2",
        "day > date 'never' AND id > 1",
        "id > 1 AND day > date 'never'",
        "id < 0 AND day > date 'never'",
        "rate > 1 / 0.0",
        "NOT (day > date '1994-01-01')",
    ];
    let functions = HashMap::new();
    let controls = controls();
    let params = [Value::Int64(3)];

    // Act
    let answers = filters.map(|sql| {
        let expression = crate::sql::parser::parse_expression(sql).expect("filter");
        let together = filter_batches(
            vec![rows()],
            &expression,
            &params,
            None,
            &functions,
            None,
            &controls,
        )
        .map(|batches| ids(&batches.concat()))
        .map_err(|error| error.to_string());
        let filter = ControlledFilter::new(&expression, &params, None, &functions, None, &controls);
        let mut alone = Ok(Vec::new());
        for row in rows() {
            match (filter.matches(&row), &mut alone) {
                (Ok(true), Ok(kept)) => kept.push(row),
                (Ok(false), _) => {}
                (Err(error), _) => {
                    alone = Err(error.to_string());
                    break;
                }
                (Ok(true), Err(_)) => unreachable!("the loop ends at the first error"),
            }
        }
        (sql, together, alone.map(|rows| ids(&rows)))
    });

    // Assert
    for (sql, together, alone) in answers {
        println!("{sql}: {together:?}");
        assert_eq!(together, alone, "{sql}");
    }
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2768.
#[test]
fn should_read_filter_constants_once_for_all_rows() {
    // Arrange
    let expression = crate::sql::parser::parse_expression(
        "day >= date '1994-01-01' AND rate BETWEEN 0.05 AND 0.07 AND day < date '1995-01-01'",
    )
    .expect("filter");
    let functions = HashMap::new();
    let controls = controls();

    // Act
    let visits = [1, 20].map(|copies| {
        constants::take_constant_visits();
        filter_batches(
            vec![(0..copies).flat_map(|_| rows()).collect()],
            &expression,
            &[],
            None,
            &functions,
            None,
            &controls,
        )
        .expect("filter");
        constants::take_constant_visits()
    });

    // Assert
    assert!(visits[0] > 0);
    assert_eq!(visits[0], visits[1]);
}

/// Refs #2768.
#[test]
fn should_keep_filter_constants_out_of_function_bodies() {
    // Arrange
    let expression =
        crate::sql::parser::parse_expression("rate > 0.01 AND unbound(id) IS NOT NULL")
            .expect("filter");
    let functions = HashMap::from([(
        "unbound".to_owned(),
        FunctionMeta {
            definition_semantics_version: 0,
            name: "unbound".into(),
            args: vec![FunctionArgMeta {
                name: "x".into(),
                data_type: DataType::Int,
            }],
            return_type: DataType::Extended(ExtendedType::Numeric(None)),
            volatility: Volatility::Immutable,
            body: "$1".into(),
            object_id: 0,
        },
    )]);
    let controls = controls();

    // Act
    let kept = filter_batches(
        vec![rows()],
        &expression,
        &[],
        None,
        &functions,
        None,
        &controls,
    )
    .expect("filter");

    // Assert
    assert_eq!(ids(&kept.concat()), []);
}
