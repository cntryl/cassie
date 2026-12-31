use super::super::{DocumentWriteBatchOptions, DocumentWriteBatchReport, DocumentWriteOp};
use super::{Midge, LOOKUP_CALLS};
use crate::catalog::FieldConstraint;
use cassie_core::types::{DataType, FieldSchema, Schema};

const TABLE: &str = "postgres.public.replaced";
const ROWS: usize = 64;

fn id(row: usize) -> String {
    format!("row-{row:03}")
}

fn put(id: String, value: &str) -> DocumentWriteOp {
    DocumentWriteOp::Put {
        id,
        payload: serde_json::json!({ "value": value }),
    }
}

/// Rows `row-000` to `row-063`, each with its id as its value.
fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory store");
    midge.ensure_families_ready().expect("families");
    midge.create_namespace("postgres.public").expect("schema");
    let fields = vec![FieldSchema {
        name: "value".to_owned(),
        data_type: DataType::Text,
        nullable: true,
    }];
    midge
        .create_collection(TABLE, Schema { fields })
        .expect("table");
    let rows = (0..ROWS).map(|row| put(id(row), &id(row)));
    write(&midge, rows.collect());
    midge
}

fn write(midge: &Midge, batch: Vec<DocumentWriteOp>) -> DocumentWriteBatchReport {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.rollup_change_fields = vec!["value".to_owned()];
    midge
        .apply_document_write_batch_with_options(TABLE, batch, &options)
        .expect("write batch")
}

/// The value that each write of the batch replaced.
fn replaced(report: &DocumentWriteBatchReport) -> Vec<Option<String>> {
    let rows = report.rollup_changes.rows.iter();
    rows.map(|row| {
        let before = row.before.as_ref()?;
        before["value"].as_str().map(str::to_owned)
    })
    .collect()
}

#[test]
fn should_read_the_rows_that_a_batch_replaces_together() {
    // Arrange
    let midge = fixture();
    let batch = (0..ROWS).rev().map(|row| put(id(row), "new"));
    let batch = batch.collect::<Vec<_>>();
    let _setup = LOOKUP_CALLS.take();

    // Act
    let report = write(&midge, batch);
    let calls = LOOKUP_CALLS.take();

    // Assert
    let expected = (0..ROWS).rev().map(|row| Some(id(row)));
    assert_eq!(replaced(&report), expected.collect::<Vec<_>>());
    assert!((1..=4).contains(&calls), "{calls} calls for {ROWS} rows");
}

#[test]
fn should_read_the_rows_of_a_batch_with_a_unique_value_together() {
    // Arrange
    let midge = fixture();
    let mut constraint = FieldConstraint::<()>::new("value");
    constraint.unique = true;
    midge
        .save_constraints(TABLE, &[constraint])
        .expect("unique constraint");
    let batch = (0..ROWS).map(|row| put(id(row), &format!("new-{row}")));
    let batch = batch.collect::<Vec<_>>();
    let _setup = LOOKUP_CALLS.take();

    // Act
    let report = write(&midge, batch);
    let calls = LOOKUP_CALLS.take();

    // Assert
    assert_eq!(replaced(&report).iter().flatten().count(), ROWS);
    assert!((1..=8).contains(&calls), "{calls} calls for {ROWS} rows");
}

#[test]
fn should_show_a_write_what_an_earlier_write_of_its_batch_left() {
    // Arrange
    let midge = fixture();
    let delete = |row| DocumentWriteOp::Delete { id: id(row) };
    let batch = vec![
        put(id(0), "zero"),
        put(id(1), "one"),
        put(id(2), "two"),
        put(id(1), "one again"),
        delete(2),
        put(id(3), "three"),
        put(id(2), "two again"),
        delete(1),
        put(id(1), "back"),
        put("new".to_owned(), "first"),
        put("new".to_owned(), "second"),
    ];

    // Act
    let report = write(&midge, batch);

    // Assert
    let some = |value: &str| Some(value.to_owned());
    assert_eq!(
        replaced(&report),
        [
            Some(id(0)),
            Some(id(1)),
            Some(id(2)),
            some("one"),
            some("two"),
            Some(id(3)),
            None,
            some("one again"),
            None,
            None,
            some("first"),
        ]
    );
}
