use super::TransferAdmission;
use crate::config::CassieRuntimeLimits;
use crate::runtime::RuntimeState;
use std::num::NonZeroUsize;
use std::time::Instant;

#[test]
fn should_release_the_tentative_transfer_charge_when_the_connection_refuses() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits {
        query_memory_budget_bytes: 16,
        shared_query_memory_budget_bytes: NonZeroUsize::new(64),
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let request = runtime.query_controls(Instant::now());
    let connection = runtime.query_controls(Instant::now());
    let available_request = request.reserve_query_memory(0).unwrap();
    let old_owner = connection.reserve_query_memory(8).unwrap();

    // Act
    let refused = TransferAdmission::reserve(9, &available_request, &connection);

    // Assert
    assert!(refused.is_err());
    assert_eq!(request.current_query_memory_bytes(), 0);
    assert_eq!(connection.current_query_memory_bytes(), old_owner.bytes());
    assert!(TransferAdmission::reserve(8, &available_request, &connection).is_ok());
}

#[test]
fn should_hold_the_active_native_charge_until_the_last_worker_exposure_drops() {
    // Arrange
    use super::{ActiveSortSpillMemory, Ownership};
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    let runtime = RuntimeState::new(CassieRuntimeLimits {
        query_memory_budget_bytes: 4096,
        shared_query_memory_budget_bytes: NonZeroUsize::new(16 * 1024),
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let request = runtime.query_controls(Instant::now());
    let connection = runtime.query_controls(Instant::now());
    let instance = Arc::new(Semaphore::new(1));
    let slots = Arc::new(Semaphore::new(1));
    let owner = Arc::new(Ownership {
        allowance: connection.reserve_query_memory(32).unwrap(),
        _instance_permit: Arc::clone(&instance).try_acquire_owned().unwrap(),
        _connection_permit: Arc::clone(&slots).try_acquire_owned().unwrap(),
    });
    let active = ActiveSortSpillMemory::reserve(&request, &owner).unwrap();
    let worker = active.clone();
    let charged = request.current_query_memory_bytes();

    // Act
    drop((active, owner));
    let while_worker_lives = request.current_query_memory_bytes();
    let held = (instance.available_permits(), slots.available_permits());
    drop(worker);

    // Assert
    assert!(charged >= 32);
    assert_eq!(while_worker_lives, charged);
    assert_eq!(held, (0, 0));
    assert_eq!(request.current_query_memory_bytes(), 0);
    assert_eq!(connection.current_query_memory_bytes(), 0);
    assert_eq!(
        (instance.available_permits(), slots.available_permits()),
        (1, 1)
    );
}

/// Refs #1674. The two output fields share the ordinary `DataRow` length word.
#[test]
fn should_charge_binary_integer_and_null_frames_at_the_wire_boundary() {
    // Arrange
    use super::Encoding;

    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
    let connection = runtime.query_controls(Instant::now());
    let mut wire = Encoding {
        order: &[],
        fields: &[],
        connection: &connection,
        binary_id_bytes: Some(4),
        frame_limit: 19,
    };

    // Act
    let exact = wire.check_frame(Some(i64::from(i32::MIN)), "x");
    let oversized = wire.check_frame(Some(i64::from(i32::MIN)), "xy");
    wire.frame_limit = 14;
    let nulls = wire.check_frame(None, "");

    // Assert
    assert!(exact.is_ok());
    assert!(oversized.is_err());
    assert!(nulls.is_ok());
}

/// Refs #1674. Compare exact byte keys against the ordinary sort, including
/// NUL and prefix boundaries without involving the wire parser.
#[test]
fn should_match_the_fitting_order_given_mixed_directions_and_nullable_prefixes() {
    // Arrange
    use super::{BatchRow, Encoding, Expr, NullsOrder, OrderExpr, SortDirection, Value};
    use crate::executor::sort::{sort_rows_with_controls, EvalInput};
    use crate::types::row_identity::ROW_IDENTITY_COLUMN;
    use std::collections::HashMap;

    let runtime = RuntimeState::new(CassieRuntimeLimits::default()).unwrap();
    let request = runtime.query_controls(Instant::now());
    let connection = runtime.query_controls(Instant::now());
    let transfer = request.reserve_query_memory(0).unwrap();
    let fields = ["id".to_owned(), "payload".to_owned()];
    let rows = [
        (Some(i64::MIN), Some("a")),
        (Some(i64::MAX), Some("a")),
        (Some(-1), Some("a")),
        (Some(0), None),
        (Some(0), Some("")),
        (Some(0), Some("\0")),
        (Some(0), Some("a")),
        (Some(0), Some("a\0")),
        (Some(0), Some("aa")),
        (Some(0), Some("雪")),
        (None, Some("a")),
        (None, None),
        (Some(0), Some("a")),
    ]
    .into_iter()
    .enumerate()
    .map(|(identity, (id, text))| {
        BatchRow::new(vec![
            (
                ROW_IDENTITY_COLUMN.into(),
                Value::String(identity.to_string()),
            ),
            ("id".into(), id.map_or(Value::Null, Value::Int64)),
            (
                "payload".into(),
                text.map_or(Value::Null, |value| Value::String(value.into())),
            ),
        ])
    })
    .collect::<Vec<_>>();
    let functions = HashMap::new();
    let mut order = [
        OrderExpr {
            expr: Expr::Column(fields[0].clone()),
            direction: SortDirection::Desc,
            nulls: Some(NullsOrder::Last),
            position: None,
        },
        OrderExpr {
            expr: Expr::Column(fields[1].clone()),
            direction: SortDirection::Asc,
            nulls: Some(NullsOrder::First),
            position: None,
        },
    ];

    // Act
    let mut comparisons = Vec::new();
    for _ in 0..2 {
        let eval = EvalInput {
            order: &order,
            projection: &[],
            params: &[],
            user_functions: &functions,
            session: None,
            search_context: None,
        };
        let expected = sort_rows_with_controls(rows.clone(), &eval, &request).unwrap();
        let wire = Encoding {
            order: &order,
            fields: &fields,
            connection: &connection,
            binary_id_bytes: None,
            frame_limit: usize::MAX,
        };
        let mut encoded = rows
            .iter()
            .map(|row| (wire.encode(row, &request, &transfer).unwrap(), row))
            .collect::<Vec<_>>();
        encoded.sort_by(|(a, _), (b, _)| a.bytes[..a.key_bytes].cmp(&b.bytes[..b.key_bytes]));
        comparisons.push((expected, encoded));
        order.swap(0, 1);
    }

    // Assert
    for (expected, encoded) in comparisons {
        for (row, (record, actual)) in expected.iter().zip(encoded) {
            assert_eq!(actual.entries(), row.entries());
            let text_bytes = match &actual.entries()[2].1 {
                Value::String(text) => text.len(),
                Value::Null => 0,
                _ => unreachable!("fixture has text or null"),
            };
            assert_eq!(record.bytes.len(), record.key_bytes + 9 + text_bytes);
        }
    }
    assert_eq!(connection.current_query_memory_bytes(), 0);
    assert_eq!(request.current_query_memory_bytes(), 0);
}
