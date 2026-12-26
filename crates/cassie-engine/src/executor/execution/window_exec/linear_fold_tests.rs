use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use super::super::aggregate_exec::{observe_window_work, WindowWork};
use super::{apply_window_functions, BatchRow, QueryError, SelectItem};
use crate::app::Cassie;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::sql::ast::QueryStatement;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;

const PREFIX: &str = "ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW";

#[test]
fn should_count_the_filtered_relation_before_pagination() {
    // Arrange
    let cassie = fixture();

    // Act
    let (result, work) = observe_window_work(None, || {
        sql(
            &cassie,
            "SELECT id, COUNT(*) OVER () AS total FROM window_rows WHERE id < 7 ORDER BY id LIMIT 2 OFFSET 1",
        )
    });

    // Assert
    assert_eq!(
        result.rows(),
        [
            vec![Value::Int64(2), Value::Int64(6)],
            vec![Value::Int64(3), Value::Int64(6)]
        ]
    );
    assert_eq!(
        result.columns()[1],
        ColumnMeta::from_data_type("total", &DataType::BigInt)
    );
    assert_eq!(
        work,
        WindowWork {
            scalar: 0,
            linear: 6
        }
    );
}

#[test]
fn should_fold_each_typed_cumulative_input_once_per_partition() {
    // Arrange
    let cassie = fixture();
    let frame = format!("PARTITION BY g ORDER BY id {PREFIX}");

    // Act
    let (result, work) = observe_window_work(None, || {
        sql(
            &cassie,
            &format!(
                "SELECT id, COUNT(*) OVER ({frame}) AS rows_seen, COUNT(n) OVER ({frame}) AS nonnull, \
                   SUM(window_rows.n) OVER ({frame}) AS int_total, SUM(s) OVER ({frame}) AS small_total FROM window_rows ORDER BY id"
            ),
        )
    });

    // Assert
    assert_eq!(
        result.rows(),
        [
            row(1, 1, 0, None, None),
            row(2, 2, 1, Some(-4), Some(-2)),
            row(3, 3, 2, Some(-4), Some(-2)),
            row(4, 4, 3, Some(3), Some(3)),
            row(5, 1, 0, None, None),
            row(6, 2, 1, Some(2), Some(4)),
            row(7, 1, 0, None, None),
            row(8, 2, 0, None, None),
        ]
    );
    assert_eq!(
        &result.columns()[1..],
        ["rows_seen", "nonnull", "int_total", "small_total"]
            .map(|name| ColumnMeta::from_data_type(name, &DataType::BigInt))
    );
    assert_eq!(
        work,
        WindowWork {
            scalar: 0,
            linear: 32
        }
    );
}

#[test]
fn should_fold_cumulative_windows_with_a_computed_partition_key() {
    // Arrange
    let cassie = fixture();
    let frame = format!("PARTITION BY id % 2 ORDER BY id {PREFIX}");
    let statement = format!(
        "SELECT id, COUNT(*) OVER ({frame}) AS seen, SUM(n) OVER ({frame}) AS total \
         FROM window_rows WHERE id <= 4 ORDER BY id"
    );

    // Act
    let (result, work) = observe_window_work(None, || sql(&cassie, &statement));

    // Assert
    assert_eq!(
        result.rows(),
        [
            (1, 1, None),
            (2, 1, Some(-4)),
            (3, 2, Some(0)),
            (4, 2, Some(3))
        ]
        .map(|(id, count, sum)| vec![
            Value::Int64(id),
            Value::Int64(count),
            sum.map_or(Value::Null, Value::Int64),
        ])
    );
    assert_eq!(
        work,
        WindowWork {
            scalar: 0,
            linear: 8
        }
    );
}

#[test]
fn should_fold_the_default_frame_on_a_unique_order_key() {
    // Arrange
    let cassie = fixture();
    let statement =
        "SELECT SUM(n) OVER (ORDER BY id) AS total FROM window_rows WHERE id <= 4 ORDER BY id";

    // Act
    let (result, work) = observe_window_work(None, || sql(&cassie, statement));

    // Assert
    assert_eq!(
        result.rows(),
        [
            Value::Null,
            Value::Int64(-4),
            Value::Int64(-4),
            Value::Int64(3)
        ]
        .map(|value| vec![value])
    );
    assert_eq!(
        work,
        WindowWork {
            scalar: 0,
            linear: 4
        }
    );
}

/// Refs #2582.
#[test]
fn should_fold_a_filtered_running_count_once_per_row() {
    // Arrange
    let cassie = fixture();

    // Act
    let (result, work) = observe_window_work(None, || {
        sql(
            &cassie,
            &format!("SELECT COUNT(*) FILTER (WHERE n > 0) OVER (ORDER BY id {PREFIX}) AS v FROM window_rows WHERE id <= 4 ORDER BY id"),
        )
    });

    // Assert
    assert_eq!(
        result.rows(),
        [0, 0, 0, 1].map(|value| vec![Value::Int64(value)])
    );
    assert_eq!(work.scalar, 0);
}

#[test]
fn should_keep_noneligible_window_shapes_on_the_scalar_fold() {
    // Arrange
    let cassie = fixture();
    let cases = [
        ("COUNT(*) OVER (ORDER BY g)".into(), vec![4, 4, 4, 4]),
        (
            format!("COUNT(*) OVER (ORDER BY id + 0 {PREFIX})"),
            vec![1, 2, 3, 4],
        ),
        (
            format!("COUNT(*) OVER (ORDER BY id {PREFIX} EXCLUDE CURRENT ROW)"),
            vec![0, 1, 2, 3],
        ),
        ("COUNT(*) OVER (PARTITION BY g)".into(), vec![4, 4, 4, 4]),
        (
            format!("COUNT(n + 0) OVER (ORDER BY id {PREFIX})"),
            vec![0, 1, 2, 3],
        ),
    ];

    for (expression, expected) in cases {
        // Act
        let (result, work) = observe_window_work(None, || {
            sql(
                &cassie,
                &format!("SELECT {expression} AS v FROM window_rows WHERE id <= 4 ORDER BY id"),
            )
        });

        // Assert
        assert_eq!(
            result.rows(),
            expected
                .into_iter()
                .map(|value| vec![Value::Int64(value)])
                .collect::<Vec<_>>(),
            "{expression}"
        );
        assert_eq!(work.linear, 0, "{expression}");
        assert!(work.scalar > 0, "{expression}");
    }

    let (result, work) = observe_window_work(None, || {
        sql(
            &cassie,
            &format!("SELECT SUM(wide) OVER (ORDER BY id {PREFIX}) AS v FROM window_rows WHERE id <= 4 ORDER BY id"),
        )
    });
    assert_eq!(result.row_count(), 4);
    assert_eq!(
        work,
        WindowWork {
            scalar: 10,
            linear: 0
        }
    );
}

#[test]
fn should_leave_a_cte_shadowing_a_typed_table_on_the_scalar_fold() {
    // Arrange
    let cassie = fixture();
    let statement = format!(
        "WITH window_rows(id, n) AS (SELECT id, wide FROM public.window_rows WHERE id <= 4) \
         SELECT SUM(n) OVER (ORDER BY id {PREFIX}) AS v FROM window_rows ORDER BY id"
    );

    // Act
    let (result, work) = observe_window_work(None, || sql(&cassie, &statement));

    // Assert
    assert_eq!(result.row_count(), 4);
    assert_eq!(
        work,
        WindowWork {
            scalar: 10,
            linear: 0
        }
    );
}

#[test]
fn should_release_linear_window_memory_after_cancellation() {
    // Arrange
    let parsed = crate::sql::parse_statement(&format!(
        "SELECT COUNT(*) OVER (ORDER BY id {PREFIX}) AS total"
    ))
    .unwrap();
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    let projection: Vec<SelectItem> = select.projection;
    let types = Arc::new(vec![DataType::Int, DataType::SmallInt]);
    let rows = (0..4)
        .rev()
        .map(|id| {
            BatchRow::new(vec![
                ("id".into(), Value::Int64(id)),
                ("n".into(), Value::Int64(id + 1)),
            ])
            .with_optional_data_types(Some(Arc::clone(&types)))
        })
        .collect();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let (result, work) = observe_window_work(Some((2, cancellation)), || {
        apply_window_functions(
            vec![rows],
            &projection,
            &[],
            None,
            &HashMap::new(),
            None,
            &controls,
        )
    });

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert_eq!(
        work,
        WindowWork {
            scalar: 0,
            linear: 2
        }
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn row(id: i64, count: i64, nonnull: i64, sum: Option<i64>, small_sum: Option<i64>) -> Vec<Value> {
    vec![
        Value::Int64(id),
        Value::Int64(count),
        Value::Int64(nonnull),
        sum.map_or(Value::Null, Value::Int64),
        small_sum.map_or(Value::Null, Value::Int64),
    ]
}

fn fixture() -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    sql(&cassie, "CREATE TABLE window_rows (id INTEGER PRIMARY KEY, g INTEGER, n INTEGER, s SMALLINT, wide BIGINT)");
    sql(
        &cassie,
        "INSERT INTO window_rows VALUES \
            (1,1,NULL,NULL,NULL), (2,1,-4,-2,-4), (3,1,0,0,0), (4,1,7,5,7), \
            (5,2,NULL,NULL,NULL), (6,2,2,4,2), (7,3,NULL,NULL,NULL), (8,3,NULL,NULL,NULL)",
    );
    cassie
}

fn sql(cassie: &Cassie, statement: &str) -> QueryResult {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
}
