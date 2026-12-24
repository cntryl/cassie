use super::{BatchRow, ColumnName, DataType, Value};
use std::sync::Arc;

#[test]
fn should_resolve_exact_single_entry_without_initializing_lookup() {
    // Arrange
    for name in ["plain", "t.qualified", "\"Mixed Case\"", "\0invalid"] {
        let mut row = BatchRow::from_projected_values(vec![(name.into(), Value::Int64(7))]);
        row.set_data_types(vec![DataType::BigInt].into());
        // Act / Assert
        // Assert
        assert_eq!(row.get(name), Some(&Value::Int64(7)), "{name:?}");
        assert_eq!(row.column_type(name), Some(&DataType::BigInt), "{name:?}");
        assert!(!row.lookup_initialized(), "{name:?}");
        assert!(row.get("absent").is_none());
        assert!(!row.lookup_initialized());
        assert_eq!(row.get(name), Some(&Value::Int64(7)));
        assert_eq!(row.column_type(name), Some(&DataType::BigInt));
    }
}

#[test]
fn should_preserve_missing_type_with_outer_scope_precedence_on_exact_match() {
    // Arrange
    let mut outer = BatchRow::new(vec![("t.a".into(), Value::Int64(1))]);
    outer.set_data_types(vec![DataType::BigInt].into());
    let row = BatchRow::from_projected_values(vec![("t.a".into(), Value::Int64(2))])
        .with_outer_scope(Arc::new(outer));
    // Act / Assert
    // Assert
    assert_eq!(row.get("t.a"), Some(&Value::Int64(2)));
    assert_eq!(row.column_type("t.a"), None);
    assert!(!row.lookup_initialized());
}

#[test]
fn should_resolve_alias_with_nonexact_qualified_lookups_without_building_a_lookup() {
    // Arrange
    let alias = BatchRow::with_aliases(
        vec![("value".into(), Value::Int64(1))],
        vec![("alias".into(), 0)],
    );
    // Assert
    assert!(!alias.lookup_initialized());
    let outer = Arc::new(BatchRow::new(vec![("t.value".into(), Value::Int64(9))]));
    let inner = BatchRow::from_projected_values(vec![("value".into(), Value::Int64(1))])
        .with_outer_scope(outer);
    // Act / Assert
    assert_eq!(alias.get("value"), Some(&Value::Int64(1)));
    assert!(!alias.lookup_initialized());
    assert_eq!(alias.get("alias"), Some(&Value::Int64(1)));
    assert_eq!(inner.get("t.value"), Some(&Value::Int64(9)));
    assert!(!inner.lookup_initialized());
}

#[test]
fn should_resolve_empty_with_multi_entry_rows_without_building_a_lookup() {
    // Arrange
    let empty = BatchRow::from_projected_values(vec![]);
    let many = BatchRow::from_projected_values(vec![
        ("a".into(), Value::Int64(1)),
        ("b".into(), Value::Int64(2)),
    ]);
    // Act / Assert
    // Assert
    assert!(empty.get("a").is_none());
    assert!(!empty.lookup_initialized());
    assert_eq!(many.get("a"), Some(&Value::Int64(1)));
    assert!(!many.lookup_initialized());
}

#[test]
fn should_resolve_exact_names_before_qualified_candidates() {
    // Arrange
    let row = BatchRow::with_aliases(
        vec![
            ("t.a".into(), Value::Int64(1)),
            ("a".into(), Value::Int64(2)),
            ("t.a".into(), Value::Int64(3)),
            ("b".into(), Value::Int64(4)),
        ],
        vec![("b".into(), 0), ("c".into(), 2)],
    );
    let outer = Arc::new(BatchRow::new(vec![("u.d".into(), Value::Int64(9))]));
    let scoped = BatchRow::new(vec![("d".into(), Value::Int64(5))]).with_outer_scope(outer);

    // Act
    let resolved = ["t.a", "a", "b", "c", "\"a\"", "T.A", "missing"].map(|name| row.get(name));

    // Assert
    assert_eq!(
        resolved,
        [
            Some(&Value::Int64(1)),
            Some(&Value::Int64(2)),
            Some(&Value::Int64(4)),
            Some(&Value::Int64(3)),
            Some(&Value::Int64(2)),
            None,
            None,
        ]
    );
    assert_eq!(scoped.get("d"), Some(&Value::Int64(5)));
    assert_eq!(scoped.get("u.d"), Some(&Value::Int64(9)));
}

#[test]
fn should_prefer_the_first_entry_over_an_alias_without_building_a_lookup() {
    // Arrange
    let row = BatchRow::with_aliases(
        vec![
            ("u.id".into(), Value::Int64(1)),
            ("u.id".into(), Value::Int64(2)),
            ("p.code".into(), Value::String("read".into())),
        ],
        vec![("id".into(), 1), ("code".into(), 2)],
    );
    let built_before_read = row.lookup_initialized();

    // Act
    let values = [row.get("u.id"), row.get("id"), row.get("code")];

    // Assert
    assert!(!built_before_read);
    assert_eq!(
        values,
        [
            Some(&Value::Int64(1)),
            Some(&Value::Int64(2)),
            Some(&Value::String("read".into()))
        ]
    );
    assert!(!row.lookup_initialized());
}

#[test]
fn should_build_a_lookup_once_a_row_has_more_names_than_a_scan_covers() {
    // Arrange
    let mut values: Vec<(ColumnName, Value)> = (0..12)
        .map(|index| (format!("t.c{index}").into(), Value::Int64(index)))
        .collect();
    values.push(("t.c0".into(), Value::Int64(99)));
    let row = BatchRow::with_aliases(values, vec![("c0".into(), 12), ("t.c1".into(), 12)]);
    let built_before_read = row.lookup_initialized();

    // Act
    let resolved = [row.get("t.c0"), row.get("c0"), row.get("t.c1")];

    // Assert
    assert!(!built_before_read);
    assert_eq!(
        resolved,
        [
            Some(&Value::Int64(0)),
            Some(&Value::Int64(99)),
            Some(&Value::Int64(1))
        ]
    );
    assert!(row.lookup_initialized());
}

#[test]
fn should_read_a_repeated_qualified_entry_by_its_place() {
    // Arrange
    let slot = |place| cassie_sql::projection_slot::encode("s.x", place);
    let row = BatchRow::with_aliases(
        vec![
            ("t.x".into(), Value::Int64(1)),
            ("s.x".into(), Value::Int64(2)),
            ("s.x".into(), Value::Int64(3)),
        ],
        vec![("x".into(), 0), ("x".into(), 1), ("x".into(), 2)],
    );

    // Act
    let found = [0, 1, 2].map(|place| row.get(&slot(place)).cloned());

    // Assert
    assert_eq!(found, [Some(Value::Int64(2)), Some(Value::Int64(3)), None]);
}
