use super::super::read_ahead::SINGLE_ROWS;
use super::super::{DocumentWriteBatchOptions, DocumentWriteBatchReport, DocumentWriteOp};
use super::{Midge, LOOKUP_CALLS};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{IndexMeta, NativePublicationControlScope, StorageFamily, StorageValueHooks};
use crate::catalog::{FieldConstraint, IndexKind};
use cassie_core::types::Value;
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

/// Evaluates every index expression to the JSONB document in `value`.
fn json_text_hooks() -> StorageValueHooks {
    let mut hooks = StorageValueHooks::default().with_scalar_expression_jsonb_type(|_, _| Ok(true));
    hooks.evaluate_scalar_expression = |_, _, row| {
        let text = row.payload["value"].as_str().unwrap_or("null");
        Ok(Value::String(text.to_owned()))
    };
    hooks
}

/// Rows `row-000` to `row-063`, each with its id as its value.
fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory store");
    midge
        .install_value_hooks(json_text_hooks())
        .expect("value hooks");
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

#[test]
fn should_find_replaced_rows_under_the_old_key() {
    // Arrange
    let midge = fixture();
    let relation = midge.row_schema(TABLE).expect("schema").relation_id;
    for row in [5, 6] {
        let key = Midge::row_key(relation, &id(row));
        let family = StorageFamily::Data;
        let raw = midge.raw_get(family, &key).expect("read").expect("row");
        midge
            .raw_put(family, &Midge::doc_key(TABLE, &id(row)), &raw)
            .expect("old key");
        midge.raw_delete(family, &key).expect("remove the new key");
    }

    // Act
    let report = write(&midge, (0..ROWS).map(|row| put(id(row), "new")).collect());

    // Assert
    let expected = (0..ROWS).map(|row| Some(id(row))).collect::<Vec<_>>();
    assert_eq!(replaced(&report), expected);
    for row in [5, 6] {
        let old = midge.raw_get(StorageFamily::Data, &Midge::doc_key(TABLE, &id(row)));
        assert_eq!(old.expect("read"), None);
    }
}

/// A batch of small documents over large stored ones, of which the first `small`
/// are small too, on a table with a JSONB expression index.
fn document_fixture(small: usize) -> (Midge, impl Fn() -> Vec<DocumentWriteOp>) {
    let midge = fixture();
    let mut index = IndexMeta {
        definition_semantics_version: 0,
        collection: TABLE.to_owned(),
        name: "replaced_document".to_owned(),
        field: String::new(),
        fields: Vec::new(),
        expressions: vec!["value".to_owned()],
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: true,
        options: std::collections::BTreeMap::new(),
    };
    index.use_exact_jsonb_keys();
    index.definition_semantics_version = index.current_definition_version();
    let document = |row: usize| format!(r#"{{"k":"{row:02000}"}}"#);
    let batch = move || {
        (0..ROWS)
            .map(|row| put(id(row), &row.to_string()))
            .collect()
    };
    let stored = (0..ROWS).map(|row| {
        let value = if row < small {
            (row + ROWS).to_string()
        } else {
            document(row)
        };
        put(id(row), &value)
    });
    write(&midge, stored.collect());
    midge.put_index(&index).expect("expression index");
    (midge, batch)
}

/// Whether the batch fits each request, first with single lookups and then
/// with lookups that read ahead, which has to happen for some of the requests.
/// No request keeps what it wrote.
fn fits(small: usize, requests: impl Fn(usize) -> TestRequest) -> [Vec<bool>; 2] {
    let mut fewest_calls = [usize::MAX; 2];
    let fits = [true, false].map(|single| {
        let fits = (4..100).map(|kib| {
            let (midge, batch) = document_fixture(small);
            let options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
            let request = requests(kib * 1_024);
            let _scope = NativePublicationControlScope::enter(Some(&request.context()));
            SINGLE_ROWS.set(single);
            LOOKUP_CALLS.set(0);
            let written = midge.apply_document_write_batch_with_options(TABLE, batch(), &options);
            SINGLE_ROWS.set(false);
            if written.is_ok() {
                let fewest = &mut fewest_calls[usize::from(!single)];
                *fewest = LOOKUP_CALLS.get().min(*fewest);
            }
            written.is_ok()
        });
        fits.collect()
    });
    assert!(fewest_calls[1] < fewest_calls[0], "nothing was read ahead");
    fits
}

#[test]
fn should_not_fail_a_write_that_fits_without_reading_ahead() {
    // Arrange
    let request = TestRequest::with_budget;

    // Act
    let [expected, actual] = fits(0, request);

    // Assert
    assert!(expected.contains(&true) && expected.contains(&false));
    assert_eq!(actual, expected);
}

#[test]
fn should_not_fail_a_write_whose_rows_grow() {
    // Arrange
    let request = TestRequest::with_budget;

    // Act
    let [expected, actual] = fits(1, request);

    // Assert
    assert!(expected.contains(&true) && expected.contains(&false));
    assert_eq!(actual, expected);
}

#[test]
fn should_not_fail_a_write_that_fits_a_shared_pool() {
    // Arrange
    let request = |pool| TestRequest::with_pool(4 * 1_024 * 1_024, pool);

    // Act
    let [expected, actual] = fits(0, request);

    // Assert
    assert!(expected.contains(&true) && expected.contains(&false));
    assert_eq!(actual, expected);
}
