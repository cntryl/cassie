//! The ordinary cursor is the value, error and memory oracle for each typed read.

use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::{json, Value};

use super::super::{CassieError, Midge, MidgeRowCursor, RowDecode, RowTraversal};
use super::{COMPILES, DECODED_ROWS};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{StorageFamily, StorageRequestContext};
use crate::row_blob::{encode_row, RowSchema, TYPE_STRING};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

const TABLE: &str = "projected_integers";

fn fixture(width: usize) -> (Midge, RowSchema) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = (0..width)
        .map(|index| FieldSchema {
            name: format!("c{index}"),
            data_type: DataType::Int,
            nullable: true,
        })
        .collect();
    midge
        .create_collection(TABLE, Schema { fields })
        .expect("heap");
    let schema = midge.row_schema(TABLE).expect("schema");
    (midge, schema)
}

fn projection() -> RowDecode {
    RowDecode::ProjectedHistorical(vec!["c2".into(), "c0".into()])
}

fn cursor(midge: &Midge, schema: &RowSchema, decode: RowDecode) -> MidgeRowCursor {
    midge
        .open_row_cursor_with_schema(
            TABLE.into(),
            schema.clone(),
            false,
            decode,
            RowTraversal::CompleteSource,
        )
        .expect("heap cursor")
}

fn counts() -> (usize, usize) {
    (COMPILES.take(), DECODED_ROWS.take())
}

fn observe(
    midge: &Midge,
    mut source: MidgeRowCursor,
    typed: bool,
) -> Result<(Value, usize, usize), CassieError> {
    let owner = TestRequest::default();
    let request = owner.context();
    let row = if typed {
        source
            .try_next_typed_documents(midge, 1, &request)?
            .expect("typed")
            .pop()
    } else {
        source.next_accounted_document(midge, &request)?
    }
    .expect("one row");
    assert_eq!(row.id(), "x");
    let observed = (
        row.document().payload.clone(),
        row.accounted_bytes(),
        owner.peak_query_memory_bytes(),
    );
    drop((source, row));
    assert_eq!(owner.current_query_memory_bytes(), 0);
    Ok(observed)
}

fn compare(
    midge: &Midge,
    schema: &RowSchema,
    decode: RowDecode,
    raw: &[u8],
    hits: usize,
) -> Result<Value, CassieError> {
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "x"),
            raw,
        )
        .expect("frame");
    counts();
    let ordinary = observe(midge, cursor(midge, schema, decode.clone()), false);
    assert_eq!(counts(), (0, 0));
    let typed = observe(midge, cursor(midge, schema, decode), true);
    assert_eq!(counts(), (1, hits));
    assert_eq!(
        typed.as_ref().map_err(|error| format!("{error:?}")),
        ordinary.as_ref().map_err(|error| format!("{error:?}"))
    );
    typed.map(|(value, _, _)| value)
}

#[test]
fn should_reuse_the_exact_selection_only_within_one_typed_heap_page() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    for (id, value) in [("a", -1), ("b", 2), ("c", 3)] {
        midge
            .put_document(
                TABLE,
                Some(id.into()),
                json!({"c0":value,"c1":5,"c2":-value}),
            )
            .expect("row");
    }
    let owner = TestRequest::default();
    let request = owner.context();
    let mut source = midge
        .open_row_cursor(TABLE, projection())
        .expect("open")
        .expect("projected");
    let mut full = cursor(&midge, &schema, RowDecode::Full);
    counts();

    // Act
    let first = source
        .try_next_typed_documents(&midge, 2, &request)
        .expect("page")
        .expect("typed");
    let initial = counts();
    let second = source
        .try_next_typed_documents(&midge, 2, &request)
        .expect("tail")
        .expect("typed");
    let tail = counts();
    let all = full
        .try_next_typed_documents(&midge, 1, &request)
        .expect("full")
        .expect("typed");

    // Assert
    assert_eq!((initial, tail, counts()), ((1, 2), (1, 1), (0, 0)));
    assert_eq!(
        (first[0].id(), first[1].id(), second[0].id()),
        ("a", "b", "c")
    );
    assert_eq!(first[0].document().payload, json!({"c0":-1, "c2":1}));
    assert_eq!(first[1].document().payload, json!({"c0":2, "c2":-2}));
    assert_eq!(second[0].document().payload, json!({"c0":3, "c2":-3}));
    assert_eq!(all[0].document().payload, json!({"c0":-1, "c1":5, "c2":1}));
    drop((source, full, first, second, all));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_match_both_projection_modes_at_the_field_limits() {
    let _guard = query_scan_control_test_guard();
    for width in [2, 8, 9, 21, 63, 64, 65] {
        // Arrange
        let (midge, schema) = fixture(width);
        let mut document = json!({});
        for (index, field) in schema.fields.iter().enumerate() {
            document[&field.name] = json!(index);
        }
        let last = format!("c{}", width - 1);
        document["c0"] = json!(i32::MIN);
        document[&last] = json!(i32::MAX);
        let raw = encode_row(&schema, &document).expect("frame");
        let names = vec![last.clone(), "C0".into(), "c0".into()];
        let expected = json!({"c0":i32::MIN, (last):i32::MAX});

        // Act
        for decode in [
            RowDecode::Projected(names.clone()),
            RowDecode::ProjectedHistorical(names),
        ] {
            let value = compare(&midge, &schema, decode, &raw, usize::from(width <= 64));

            // Assert
            assert_eq!(value.expect("selected"), expected);
        }
        if width >= 9 {
            for selected in [8, 9] {
                let fields = (0..selected).map(|index| format!("c{index}")).collect();
                let value = compare(
                    &midge,
                    &schema,
                    RowDecode::Projected(fields),
                    &raw,
                    usize::from(width <= 64 && selected <= 8),
                )
                .expect("output");
                assert_eq!(value.as_object().expect("fields").len(), selected);
            }
        }
    }
}

// Three active fields, one byte per bitmap. Each 13-byte entry holds ID, tag, offset, length.
const DIRECTORY: usize = 23;
const ENTRY: usize = 13;
const PAYLOAD: usize = DIRECTORY + 3 * ENTRY;

fn canonical(schema: &RowSchema) -> Vec<u8> {
    encode_row(schema, &json!({"c0":-7, "c1":19, "c2":23})).expect("canonical")
}

#[test]
fn should_delegate_valid_noncanonical_frames_to_the_original_decoder() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    let raw = canonical(&schema);
    let mut reordered = raw.clone();
    reordered[DIRECTORY..PAYLOAD].rotate_left(ENTRY);
    let mut duplicate = raw.clone();
    duplicate[DIRECTORY - 1] = 4;
    let mut superseded = raw[DIRECTORY..DIRECTORY + ENTRY].to_vec();
    superseded[4] = TYPE_STRING;
    duplicate.splice(DIRECTORY..DIRECTORY, superseded);
    let mut drift = raw.clone();
    drift[5..9].copy_from_slice(&2_u32.to_be_bytes());
    let mut padding = raw.clone();
    padding[17] |= 0x80;
    let mut stale_max = raw;
    stale_max[12] = 4;

    // Act
    for row in [reordered, duplicate, drift, padding, stale_max] {
        let value = compare(&midge, &schema, projection(), &row, 0);

        // Assert
        assert_eq!(value.expect("ordinary valid"), json!({"c0":-7, "c2":23}));
    }
}

#[test]
fn should_preserve_exact_decode_failures_for_the_whole_directory() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    let raw = canonical(&schema);
    let mut wrong_tag = raw.clone();
    wrong_tag[DIRECTORY + 4] = TYPE_STRING;
    let mut wrong_width = raw.clone();
    wrong_width[DIRECTORY + 12] = 7;
    wrong_width[DIRECTORY + ENTRY + 8] = 7;
    wrong_width[DIRECTORY + ENTRY + 12] = 9;
    let mut overlap = raw.clone();
    overlap[DIRECTORY + ENTRY + 8] = 7;
    let mut outside = raw.clone();
    outside[DIRECTORY + ENTRY + 9..DIRECTORY + 2 * ENTRY].fill(u8::MAX);
    let mut trailing = raw.clone();
    trailing.push(0);
    let mut truncated = raw;
    truncated.truncate(PAYLOAD - 1);

    // Act
    for row in [
        wrong_tag,
        wrong_width,
        overlap,
        outside,
        trailing,
        truncated,
    ] {
        let outcome = compare(&midge, &schema, projection(), &row, 0);

        // Assert
        assert!(matches!(outcome, Err(CassieError::Codec(_))));
    }
}

#[test]
fn should_preserve_storage_i64_values_beyond_the_sql_integer_bounds() {
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    for value in [i64::from(i32::MAX) + 1, i64::from(i32::MIN) - 1] {
        // Arrange
        let mut raw = canonical(&schema);
        raw[PAYLOAD..PAYLOAD + 8].copy_from_slice(&value.to_be_bytes());

        // Act
        let output = compare(&midge, &schema, projection(), &raw, 0);

        // Assert
        assert_eq!(output.expect("original i64"), json!({"c0":value,"c2":23}));
    }
}

#[test]
fn should_preserve_missing_fields_nulls_or_unresolved_selections() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    let missing = encode_row(&schema, &json!({"c1":7,"c2":5})).expect("missing");
    let null = encode_row(&schema, &json!({"c0":null,"c1":7,"c2":5})).expect("null");
    let raw = canonical(&schema);

    // Act
    let absent = compare(&midge, &schema, projection(), &missing, 0);
    let present = compare(&midge, &schema, projection(), &null, 0);
    let unknown = compare(
        &midge,
        &schema,
        RowDecode::Projected(vec!["c2".into(), "unknown".into()]),
        &raw,
        0,
    );
    let empty = compare(&midge, &schema, RowDecode::Projected(Vec::new()), &raw, 0);

    // Assert
    assert_eq!(absent.expect("absent"), json!({"c2":5}));
    assert_eq!(present.expect("present"), json!({"c0":null,"c2":5}));
    assert_eq!(unknown.expect("unknown"), json!({"c2":23}));
    assert_eq!(empty.expect("empty"), json!({}));
}

#[test]
fn should_skip_unused_json_but_route_selected_json_through_the_hook() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, mut schema) = fixture(3);
    schema.fields[1].data_type = DataType::Json;
    let mut raw = canonical(&schema);
    raw[PAYLOAD + 8] = b'?';

    // Act
    let skipped = compare(&midge, &schema, projection(), &raw, 1);
    let selected = compare(
        &midge,
        &schema,
        RowDecode::Projected(vec!["c1".into()]),
        &raw,
        0,
    );

    // Assert
    assert_eq!(
        skipped.expect("unused malformed JSON"),
        json!({"c0":-7,"c2":23})
    );
    assert!(matches!(selected, Err(CassieError::Parse(_))));
}

#[test]
fn should_respect_exact_spelling_through_renames_shadowing_or_retirement() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, mut schema) = fixture(3);
    let raw = canonical(&schema);
    schema.rename_field("c0", "Old.\"X").expect("rename");
    let quoted = RowDecode::Projected(vec![r#""Old.""X""#.into()]);

    // Act
    let old = compare(&midge, &schema, projection(), &raw, 0);
    let current = compare(&midge, &schema, quoted.clone(), &raw, 0);
    schema
        .add_field(FieldSchema {
            name: "c0".into(),
            data_type: DataType::Int,
            nullable: true,
        })
        .expect("shadow");
    let shadowed = compare(&midge, &schema, projection(), &raw, 0);
    assert!(schema.retire_field("c2"));
    let retired = compare(&midge, &schema, projection(), &raw, 0);
    let mut fresh = schema.clone();
    fresh.fields.truncate(3);
    fresh.next_field_id = 4;
    for field in &mut fresh.fields {
        field.aliases.clear();
        field.retired = false;
    }
    let renamed = encode_row(&fresh, &json!({"Old.\"X":17,"c1":1,"c2":2})).expect("new");
    let exact = compare(&midge, &fresh, quoted, &renamed, 1);

    // Assert
    assert_eq!(old.expect("historical"), json!({"c0":-7,"c2":23}));
    assert_eq!(current.expect("current"), json!({"Old.\"X":-7}));
    assert_eq!(shadowed.expect("new active name"), json!({"c2":23}));
    assert_eq!(retired.expect("retired alias"), json!({"c2":23}));
    assert_eq!(exact.expect("escaped"), json!({"Old.\"X":17}));
}

#[test]
fn should_decline_stale_or_ambiguous_schema_identity() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    let raw = canonical(&schema);
    let mut stale = schema.clone();
    stale.fields[1].normalized_name = "c0".into();
    let mut names = schema.clone();
    names.fields[1].name = "c0".into();
    names.fields[1].normalized_name = "c0".into();
    let mut ids = schema.clone();
    ids.fields[1].field_id = 1;
    let mut reordered = schema.clone();
    reordered.fields.swap(0, 2);
    let mut generation = schema.clone();
    generation.fields[1].added_version = 2;
    let mut alias = schema.clone();
    alias.fields[1].aliases.push("prior".into());
    let mut retired = schema;
    retired.fields[1].retired = true;

    // Act
    for descriptor in [stale, ids, reordered, generation, alias, retired] {
        let value = compare(&midge, &descriptor, projection(), &raw, 0);

        // Assert
        assert_eq!(value.expect("ordinary keys"), json!({"c0":-7,"c2":23}));
    }
    let collision = compare(&midge, &names, projection(), &raw, 0);
    assert_eq!(collision.expect("last value"), json!({"c0":19,"c2":23}));
}

#[test]
fn should_wait_for_an_admitted_valid_id_before_resolving_a_selection() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut empty = cursor(&midge, &schema, projection());
    let mut invalid = Midge::row_prefix(schema.relation_id);
    invalid.push(0x80);
    midge
        .raw_put(StorageFamily::Data, &invalid, &[0xff])
        .expect("invalid ID");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "é"),
            &canonical(&schema),
        )
        .expect("valid");
    let mut source = cursor(&midge, &schema, projection());
    counts();

    // Act
    let none = empty
        .try_next_typed_documents(&midge, 1, &request)
        .expect("empty")
        .expect("typed");
    set_query_scan_cancellation_after_entries(Some(1));
    let cancelled = source.try_next_typed_documents(&midge, 1, &request);
    set_query_scan_cancellation_after_entries(None);
    let skipped = counts();
    let rows = cursor(&midge, &schema, projection())
        .try_next_typed_documents(&midge, 1, &request)
        .expect("refill")
        .expect("typed");

    // Assert
    assert_eq!(none.len(), 0);
    assert!(matches!(cancelled, Err(CassieError::QueryCanceled)));
    assert_eq!(skipped, (0, 0));
    assert_eq!(counts(), (1, 1));
    assert_eq!(rows[0].id(), "é");
    drop((empty, source, rows));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_exact_local_or_shared_decode_admission() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, schema) = fixture(3);
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "x"),
            &canonical(&schema),
        )
        .expect("row");
    let (_, retained, peak) =
        observe(&midge, cursor(&midge, &schema, projection()), false).expect("ordinary");
    for shared in [false, true] {
        for limit in [peak - 1, peak] {
            let pool = RequestMemory::new(limit);
            let memory = if shared {
                RequestMemory::with_shared_budget(usize::MAX, &pool)
            } else {
                RequestMemory::new(limit)
            };
            let request = StorageRequestContext::new(
                None,
                Interruption::new(None, &RequestCancellation::new()),
                &memory,
            );
            counts();

            // Act
            let result =
                cursor(&midge, &schema, projection()).try_next_typed_documents(&midge, 1, &request);

            // Assert
            if limit == peak {
                let docs = result.expect("at peak").expect("typed");
                assert_eq!(counts(), (1, 1));
                assert_eq!(docs[0].accounted_bytes(), retained);
                assert_eq!(memory.peak_bytes(), peak);
                assert_eq!(memory.current_bytes(), retained);
            } else {
                assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
                assert_eq!(counts(), (0, 0));
                assert_eq!(memory.budget_refusal_revision(), 1);
            }
            assert_eq!(memory.current_bytes(), 0);
            assert_eq!(pool.current_bytes(), 0);
        }
    }
}
