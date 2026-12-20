use cassie::types::{DataType, Value};
use cassie_catalog::catalog::IndexKind;
use cassie_runtime::QueryResult;
use serde_json::Value as Json;

use super::{
    Fixture, Proposal, Work, Workload, DENSE_COLUMNS, INDEX, PREFLIGHT_ROWS, ROW_KEY, TABLE,
    TARGET_ID,
};

pub(super) fn should_update_the_reserved_row_using_the_proposed_values(fixture: &Fixture) {
    // Arrange
    assert_reserved_owner(fixture);
    let initial = fixture
        .cassie
        .midge
        .get_document(TABLE, ROW_KEY)
        .expect("read original indexed mutation row")
        .expect("fixture row exists");
    assert_eq!(initial.payload["display.label"], Proposal::Low.label());
    assert_eq!(initial.payload["score"], Proposal::Low.score());
    assert_eq!(initial.payload["doc"]["seed"], 0);
    assert_eq!(initial.payload["note"], "stale");
    assert_eq!(initial.payload["spare"], "seed");
    let before = fixture.work();

    // Act
    let changed = fixture.upsert(Proposal::High);
    let restored = fixture.upsert(Proposal::Low);

    // Assert
    assert_returned_row(&changed, fixture.workload, Proposal::High);
    assert_returned_row(&restored, fixture.workload, Proposal::Low);
    assert_returned_types(&changed, fixture.workload);
    assert_returned_types(&restored, fixture.workload);
    // Post-commit maintenance eagerly verifies a small collection by
    // visiting every source row. The conflict owner still comes from the index.
    let preflight_rows = u64::try_from(PREFLIGHT_ROWS).expect("preflight size fits u64");
    assert_work(&before, &fixture.work(), 2, preflight_rows);
    assert_reserved_owner(fixture);
    assert_stored_row(fixture, Proposal::Low);
}

pub(super) fn assert_reserved_owner(fixture: &Fixture) {
    let index = fixture
        .cassie
        .midge
        .get_index(TABLE, INDEX)
        .expect("fetch mutation arbiter")
        .expect("unique scalar mutation index exists");
    assert_eq!(index.kind, IndexKind::Scalar);
    assert!(index.unique);
    assert!(index.predicate.is_none());
    assert_eq!(index.expressions, Vec::<String>::new());
    assert_eq!(index.normalized_fields(), ["id"]);
    assert_eq!(
        fixture
            .cassie
            .midge
            .unique_scalar_index_reservation_owner(TABLE, &index, &[Json::from(TARGET_ID)])
            .expect("read committed scalar reservation")
            .as_deref(),
        Some(ROW_KEY)
    );
}

pub(super) fn assert_returned_row(result: &QueryResult, workload: Workload, proposal: Proposal) {
    assert_eq!(result.command(), "INSERT 0 1");
    let [row] = result.rows() else {
        panic!("upsert must return exactly one row");
    };
    let [Value::Int64(id), Value::String(label), Value::Int64(score), Value::Bool(is_sql_null), Value::String(note), Value::Null, dense @ ..] =
        row.as_slice()
    else {
        panic!("upsert returned unexpected values: {row:?}");
    };
    assert_eq!(*id, TARGET_ID);
    assert_eq!(label, proposal.label());
    assert_eq!(*score, proposal.score());
    assert!(
        *is_sql_null,
        "the JSON default must not replace explicit SQL NULL"
    );
    assert_eq!(note, "stock", "DEFAULT must evaluate to the declared text");
    if workload.is_wide() {
        assert_eq!(dense, [Value::Int64(proposal.score())]);
    } else {
        let expected: &[Value] = &[];
        assert_eq!(dense, expected);
    }
}

fn assert_returned_types(result: &QueryResult, workload: Workload) {
    let mut fields = vec![
        ("id", DataType::BigInt),
        ("label", DataType::Text),
        ("score", DataType::BigInt),
        ("sql_null", DataType::Boolean),
        ("note", DataType::Text),
        ("spare", DataType::Text),
    ];
    if workload.is_wide() {
        fields.push(("dense_field", DataType::BigInt));
    }
    assert_eq!(result.columns().len(), fields.len());
    for (column, (name, data_type)) in result.columns().iter().zip(fields) {
        assert_eq!(column.name, name);
        assert_eq!(column.type_oid, data_type.type_oid(), "{name}");
    }
}

pub(super) fn assert_stored_row(fixture: &Fixture, proposal: Proposal) {
    let row = fixture
        .cassie
        .midge
        .get_document(TABLE, ROW_KEY)
        .expect("read updated row by its original storage identity")
        .expect("fixed row remains present");
    assert_eq!(row.id, ROW_KEY);
    assert_eq!(row.payload["id"], TARGET_ID);
    assert_eq!(row.payload["display.label"], proposal.label());
    assert_eq!(row.payload["score"], proposal.score());
    assert!(row.payload.get("doc").is_none_or(Json::is_null));
    assert_eq!(row.payload["note"], "stock");
    assert!(row.payload.get("spare").is_none_or(Json::is_null));
    if fixture.workload.is_wide() {
        for column in 0..DENSE_COLUMNS - 1 {
            assert_eq!(row.payload[&format!("pad_{column:02}")], 41);
        }
        assert_eq!(row.payload["pad_39"], proposal.score());
        assert!(row.payload.get("pad_47").is_none_or(Json::is_null));
    }
}

pub(super) fn assert_work(
    before: &Work,
    after: &Work,
    calls: u64,
    scan_entries_per_statement: u64,
) {
    assert_eq!(
        after.generation,
        before.generation + calls,
        "one committed source-row change per statement"
    );
    assert_eq!(
        after.runtime.query.count,
        before.runtime.query.count + calls
    );
    assert_eq!(
        after.runtime.query.rows_returned_total,
        before.runtime.query.rows_returned_total + calls
    );
    assert_eq!(
        after.runtime.query.errors_total,
        before.runtime.query.errors_total
    );
    assert_eq!(
        after.native_scan_entries,
        before.native_scan_entries + calls * scan_entries_per_statement
    );
    assert_eq!(
        after.runtime.read_paths.collection_scans,
        before.runtime.read_paths.collection_scans
    );
    assert_eq!(
        after.runtime.read_paths.dml_full_scan_total,
        before.runtime.read_paths.dml_full_scan_total
    );
    assert_eq!(
        after.runtime.execution_result_cache.hits,
        before.runtime.execution_result_cache.hits
    );
    assert_eq!(
        after.runtime.plan_cache.hits,
        before.runtime.plan_cache.hits
    );
}
