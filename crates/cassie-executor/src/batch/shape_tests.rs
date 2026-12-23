use super::*;

fn row(names: &[&str], first: i64) -> BatchRow {
    BatchRow::new(
        names
            .iter()
            .zip(first..)
            .map(|(name, value)| ((*name).into(), Value::Int64(value)))
            .collect(),
    )
}

fn qualify(entries: &RowEntries, existing: &[(ColumnName, usize)]) -> RowAliases {
    let mut aliases = existing.to_vec();
    aliases.extend(
        entries
            .iter()
            .enumerate()
            .map(|(index, (name, _))| (format!("t.{name}").into(), index)),
    );
    aliases
}

#[test]
fn should_share_names_and_aliases_between_rows_with_equal_names() {
    // Arrange
    let mut cache = ShapeCache::new();
    let names = (0..20).map(|index| format!("c{index}")).collect::<Vec<_>>();
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let first = cache.realias(row(&names, 1), qualify);

    // Act
    let second = cache.realias(row(&names, 100), qualify);
    let read = [first.get("t.c3"), second.get("t.c3")];

    // Assert
    assert_eq!(read, [Some(&Value::Int64(4)), Some(&Value::Int64(103))]);
    assert!(std::ptr::eq(first.aliases(), second.aliases()));
    assert!(second.lookup_initialized());
    assert_eq!(second.pending_lookup_bytes().expect("lookup bytes"), 0);
    assert_eq!(
        second.owned_body_bytes().expect("body bytes"),
        20 * size_of::<(ColumnName, Value)>()
    );
}

#[test]
fn should_rebuild_the_aliases_when_the_entry_names_change() {
    // Arrange
    let mut cache = ShapeCache::new();
    let first = cache.realias(row(&["a", "b"], 1), qualify);

    // Act
    let second = cache.realias(row(&["b", "a"], 1), qualify);

    // Assert
    assert_eq!(first.get("t.a"), Some(&Value::Int64(1)));
    assert_eq!(second.get("t.a"), Some(&Value::Int64(2)));
}

#[test]
fn should_rebuild_the_aliases_when_the_existing_aliases_change() {
    // Arrange
    let mut cache = ShapeCache::new();
    let aliased = |alias: &str| {
        BatchRow::with_aliases(vec![("a".into(), Value::Int64(1))], vec![(alias.into(), 0)])
    };
    let first = cache.realias(aliased("x"), qualify);

    // Act
    let second = cache.realias(aliased("y"), qualify);

    // Assert
    assert_eq!(first.get("x"), Some(&Value::Int64(1)));
    assert_eq!(second.get("x"), None);
    assert_eq!(second.get("y"), Some(&Value::Int64(1)));
}

#[test]
fn should_keep_other_rows_unchanged_when_one_row_of_a_shape_gains_a_value() {
    // Arrange
    let mut cache = ShapeCache::new();
    let mut first = cache.realias(row(&["a"], 1), qualify);
    let second = cache.realias(row(&["a"], 2), qualify);

    // Act
    ColumnAppender::new("w", "rank")
        .append(&mut first, Value::Int64(9))
        .expect("append");

    // Assert
    assert_eq!(first.get("rank"), Some(&Value::Int64(9)));
    assert_eq!(first.get("t.a"), Some(&Value::Int64(1)));
    assert_eq!(second.get("rank"), None);
    assert_eq!(second.get("t.a"), Some(&Value::Int64(2)));
}

#[test]
fn should_append_a_column_to_every_row_under_one_shared_shape() {
    // Arrange
    let mut cache = ShapeCache::new();
    let mut rows = [1, 2, 3].map(|value| cache.realias(row(&["a"], value), qualify));
    let mut appender = ColumnAppender::new("w", "rank");

    // Act
    for (rank, row) in (10..).zip(&mut rows) {
        appender.append(row, Value::Int64(rank)).expect("append");
    }

    // Assert
    for (rank, row) in (10..).zip(&rows) {
        assert_eq!(row.get("rank"), Some(&Value::Int64(rank)));
        assert_eq!(row.get("t.a"), Some(&Value::Int64(rank - 9)));
        assert!(Arc::ptr_eq(
            row.shape.get().expect("shape"),
            rows[0].shape.get().expect("shape")
        ));
    }
}
