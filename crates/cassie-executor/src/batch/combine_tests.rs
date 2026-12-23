use super::{RowCombiner, LAYOUTS};
use crate::batch::{rows_bytes, BatchRow};
use cassie_core::types::{ColumnName, DataType, Value};
use std::sync::Arc;

fn row(relation: &str, names: &[&str], data_type: DataType) -> BatchRow {
    let values = names
        .iter()
        .map(|name| {
            (
                ColumnName::from(*name),
                Value::String(format!("{relation}.{name}")),
            )
        })
        .collect();
    let aliases = names
        .iter()
        .enumerate()
        .map(|(index, name)| (ColumnName::from(format!("{relation}.{name}")), index))
        .collect();
    BatchRow::with_aliases(values, aliases).with_optional_data_types(Some(Arc::new(vec![
        data_type;
        names
            .len()
    ])))
}

#[test]
fn should_place_entries_aliases_and_types_side_by_side() {
    // Arrange
    let left = row("a", &["id", "name"], DataType::Text);
    let right = row("b", &["id"], DataType::BigInt);

    // Act
    let joined = RowCombiner::new().combine(&[&left, &right]);

    // Assert
    assert_eq!(joined.get("a.id"), Some(&Value::String("a.id".to_owned())));
    assert_eq!(joined.get("b.id"), Some(&Value::String("b.id".to_owned())));
    assert_eq!(joined.get("id"), Some(&Value::String("a.id".to_owned())));
    assert_eq!(
        joined.data_types(),
        [DataType::Text, DataType::Text, DataType::BigInt]
    );
}

#[test]
fn should_share_one_shape_and_type_list_between_rows_of_the_same_relations() {
    // Arrange
    let left = [
        row("a", &["id"], DataType::Text),
        row("a", &["id"], DataType::Text),
    ];
    let right = row("b", &["id"], DataType::Text);
    let mut combiner = RowCombiner::new();

    // Act
    let joined = left
        .iter()
        .map(|left| combiner.combine(&[left, &right]))
        .collect::<Vec<_>>();

    // Assert
    assert!(Arc::ptr_eq(
        joined[0].shape.get().expect("shape"),
        joined[1].shape.get().expect("shape")
    ));
    assert!(Arc::ptr_eq(
        joined[0].type_list().expect("types"),
        joined[1].type_list().expect("types")
    ));
}

#[test]
fn should_not_share_a_layout_between_rows_with_other_names_or_types() {
    // Arrange
    let right = row("b", &["id"], DataType::Text);
    let mut combiner = RowCombiner::new();
    let _first = combiner.combine(&[&row("a", &["id"], DataType::Text), &right]);

    // Act
    let renamed = combiner.combine(&[&row("a", &["key"], DataType::Text), &right]);
    let aliased = combiner.combine(&[&row("c", &["id"], DataType::Text), &right]);
    let retyped = combiner.combine(&[&row("a", &["id"], DataType::BigInt), &right]);

    // Assert
    assert_eq!(
        renamed.get("a.key"),
        Some(&Value::String("a.key".to_owned()))
    );
    assert_eq!(aliased.get("c.id"), Some(&Value::String("c.id".to_owned())));
    assert!(aliased.aliases().iter().all(|(name, _)| name != "a.id"));
    assert_eq!(retyped.data_types()[0], DataType::BigInt);
    assert_eq!(combiner.layouts.len(), LAYOUTS);
}

#[test]
fn should_keep_only_the_named_entries_and_their_aliases() {
    // Arrange
    let left = row("a", &["id", "name"], DataType::Text);
    let right = row("b", &["id", "name"], DataType::BigInt);
    let kept = vec![
        (1, "name".to_owned()),
        (0, "id".to_owned()),
        (1, "gone".to_owned()),
    ];

    // Act
    let joined = RowCombiner::keeping(kept).combine(&[&left, &right]);

    // Assert
    assert_eq!(joined.entries().len(), 2);
    assert_eq!(
        joined.get("b.name"),
        Some(&Value::String("b.name".to_owned()))
    );
    assert_eq!(joined.get("a.id"), Some(&Value::String("a.id".to_owned())));
    assert_eq!(joined.aliases().len(), 2);
    assert_eq!(joined.data_types(), [DataType::BigInt, DataType::Text]);
}

#[test]
fn should_keep_the_entries_whose_names_are_read() {
    // Arrange
    let left = row("a", &["id", "body"], DataType::Text);
    let right = row("b", &["body", "id"], DataType::BigInt);

    // Act
    let joined = RowCombiner::keeping_names(|name| name == "id").combine(&[&left, &right]);

    // Assert
    assert_eq!(joined.entries().len(), 2);
    assert_eq!(joined.get("a.id"), Some(&Value::String("a.id".to_owned())));
    assert_eq!(joined.get("b.id"), Some(&Value::String("b.id".to_owned())));
    assert_eq!(joined.get("a.body"), None);
    assert_eq!(joined.data_types(), [DataType::Text, DataType::BigInt]);
}

#[test]
fn should_bound_what_combined_rows_hold() {
    // Arrange
    let left = row("a", &["id", "name", "note"], DataType::Text);
    let right = row("b", &["id", "name", "note"], DataType::Text);
    let mut combiner = RowCombiner::new();
    let mut admitted = 0;
    let mut joined = Vec::new();

    // Act
    for _ in 0..3 {
        admitted += combiner
            .layout_bytes(&[&left, &right])
            .expect("layout bound");
        admitted += std::mem::size_of::<BatchRow>()
            + combiner.row_bytes(&[&left, &right]).expect("row bound");
        joined.push(combiner.combine(&[&left, &right]));
    }

    // Assert
    assert_eq!(combiner.layout_bytes(&[&left, &right]).expect("shared"), 0);
    assert!(admitted >= rows_bytes(&joined).expect("held"));
}
