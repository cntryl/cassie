//! Exact typed demand, continuation ownership and refusal ordering on a pinned heap.

use std::time::Instant;

use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
use cassie_core::types::{DataType, FieldSchema, Schema};

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{AccountedDocument, MidgeRowCursor, StorageFamily, StorageRequestContext};
use crate::catalog::collections::{CollectionMeta, CollectionStorageMode};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

use super::{CassieError, Midge, RowDecode};

const TABLE: &str = "typed_pages";

fn fixture(mode: CollectionStorageMode) -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    midge
        .create_collection_with_meta(
            TABLE,
            &Schema {
                fields: vec![FieldSchema {
                    name: "label".into(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            },
            &CollectionMeta::new_with_storage_mode(TABLE, None, mode),
        )
        .expect("create table");
    midge
}

fn put(midge: &Midge, id: &str, text: &str) {
    midge
        .put_document(
            TABLE,
            Some(id.to_owned()),
            serde_json::json!({"label": text}),
        )
        .expect("seed row");
}

fn cursor(midge: &Midge) -> MidgeRowCursor {
    midge
        .open_row_cursor(
            TABLE,
            RowDecode::ProjectedHistorical(vec!["label".to_owned()]),
        )
        .expect("open")
        .expect("cursor")
}

fn read(
    cursor: &mut MidgeRowCursor,
    midge: &Midge,
    count: usize,
    request: &StorageRequestContext<'_>,
) -> Result<Vec<AccountedDocument>, CassieError> {
    Ok(cursor
        .try_next_typed_documents(midge, count, request)?
        .expect("direct heap read"))
}

#[test]
fn should_build_provisional_terms_once_per_cursor_that_reaches_a_row() {
    // Arrange
    use super::super::accounted_page::TERM_BUILDS;

    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut empty = cursor(&midge);
    put(&midge, "a", "small");
    put(&midge, "b-long", "a wider value");
    put(&midge, "c", "last");
    let mut source = cursor(&midge);
    let mut cancelled = cursor(&midge);
    let mut denied = cursor(&midge);
    let prefix_only = TestRequest::with_budget(denied.prefix.len());
    TERM_BUILDS.set(0);

    // Act
    let none = read(&mut empty, &midge, 2, &request).expect("empty");
    set_query_scan_cancellation_after_entries(Some(1));
    let interrupted = read(&mut cancelled, &midge, 2, &request);
    set_query_scan_cancellation_after_entries(None);
    let refusal = read(&mut denied, &midge, 2, &prefix_only.context());
    let skipped = TERM_BUILDS.take();
    let first = read(&mut source, &midge, 2, &request).expect("first page");
    let first_builds = TERM_BUILDS.take();
    let tail = read(&mut source, &midge, 2, &request).expect("fresh page");
    let tail_builds = TERM_BUILDS.take();

    // Assert
    assert_eq!((none.len(), first.len(), tail.len()), (0, 2, 1));
    assert!(matches!(interrupted, Err(CassieError::QueryCanceled)));
    assert!(matches!(refusal, Err(CassieError::ResourceLimit(_))));
    assert_eq!((skipped, first_builds, tail_builds), (0, 1, 0));
    assert_eq!(
        (first[0].id(), first[1].id(), tail[0].id()),
        ("a", "b-long", "c")
    );
    assert_eq!(first[1].document().payload["label"], "a wider value");
    drop((empty, source, cancelled, denied, first, tail));
    assert_eq!(prefix_only.current_query_memory_bytes(), 0);
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_stop_at_the_requested_key_before_a_malformed_next_row() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    let owner = TestRequest::default();
    let request = owner.context();
    let mut empty = cursor(&midge);
    for index in 0..256 {
        put(&midge, &format!("{index:03}"), "ok");
    }
    let mut exact = cursor(&midge);
    put(&midge, "256", "tail");
    let mut partial = cursor(&midge);
    let mut across = cursor(&midge);
    let schema = midge.row_schema(TABLE).expect("schema");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "256"),
            &[u8::MAX],
        )
        .expect("malformed next row");
    let mut poisoned = cursor(&midge);
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    let none = read(&mut empty, &midge, 1, &request).expect("no rows");
    let zero = read(&mut poisoned, &midge, 0, &request).expect("no demand");
    let first = read(&mut poisoned, &midge, 1, &request).expect("one");
    let rest = read(&mut poisoned, &midge, 255, &request).expect("up to last valid row");
    let visited = midge.query_scan_entries_for_diagnostics() - before;
    let error = read(&mut poisoned, &midge, 1, &request).expect_err("explicit demand");
    let full = read(&mut exact, &midge, 256, &request).expect("full");
    let exhausted_early = exact.exhausted;
    let end = read(&mut exact, &midge, 1, &request).expect("prove EOF");
    let head = read(&mut partial, &midge, 256, &request).expect("first page");
    let tail = read(&mut partial, &midge, 256, &request).expect("partial page");
    let both = read(&mut across, &midge, 257, &request).expect("two bounded refills");

    // Assert
    assert_eq!((none.len(), zero.len()), (0, 0));
    assert_eq!(visited, 256);
    assert!(matches!(error, CassieError::Codec(_)));
    assert_eq!((first.len(), rest.len()), (1, 255));
    assert_eq!((full.len(), end.len()), (256, 0));
    assert!(!exhausted_early);
    assert!(exact.exhausted);
    assert_eq!((head.len(), tail.len(), both.len()), (256, 1, 257));
    assert!(partial.exhausted);
    for (index, document) in both.iter().enumerate() {
        assert_eq!(document.id(), format!("{index:03}"));
        if index < 256 {
            assert_eq!(full[index].id(), document.id());
            assert_eq!(head[index].id(), document.id());
            assert_eq!(
                if index == 0 {
                    first[0].id()
                } else {
                    rest[index - 1].id()
                },
                document.id()
            );
        }
    }
    assert_eq!(tail[0].id(), "256");
    assert_eq!(tail[0].document().payload["label"], "tail");
    assert_eq!(both.capacity(), both.len());
    drop((empty, exact, partial, across, poisoned));
    drop((first, rest, full, head, tail, both));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_refill_after_skipped_ids_without_looking_past_the_last_requested_document() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    let schema = midge.row_schema(TABLE).expect("schema");
    let mut key = Midge::row_prefix(schema.relation_id);
    midge
        .raw_put(StorageFamily::Data, &key, &[u8::MAX])
        .expect("empty suffix");
    key.push(0x80);
    midge
        .raw_put(StorageFamily::Data, &key, &[u8::MAX])
        .expect("invalid UTF-8 suffix");
    put(&midge, "é", "first");
    put(&midge, "界", "outside demand");
    let owner = TestRequest::default();
    let mut source = cursor(&midge);
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    let first = read(&mut source, &midge, 1, &owner.context()).expect("refill");
    let visits = midge.query_scan_entries_for_diagnostics() - before;
    let next = read(&mut source, &midge, 1, &owner.context()).expect("resume");

    // Assert
    assert_eq!(visits, 3);
    assert_eq!(first[0].id(), "é");
    assert_eq!(next[0].id(), "界");
    drop((first, next, source));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_leave_pending_rows_or_column_validation_to_the_normal_cursor() {
    for mode in [
        CollectionStorageMode::RowStore,
        CollectionStorageMode::ColumnStore,
    ] {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = fixture(mode);
        put(&midge, "a", "first");
        put(&midge, "b", "second");
        let owner = TestRequest::default();
        let request = owner.context();
        let mut source = cursor(&midge);
        if mode == CollectionStorageMode::RowStore {
            let page = source
                .next_accounted_page(&midge, 1, &request)
                .expect("lookahead");
            assert!(page.has_more());
        }
        let before = midge.query_scan_entries_for_diagnostics();
        let retained = owner.current_query_memory_bytes();

        // Act
        let declined = source
            .try_next_typed_documents(&midge, 1, &request)
            .expect("decline");
        let visits = midge.query_scan_entries_for_diagnostics() - before;
        let after = owner.current_query_memory_bytes();
        let next = source
            .next_accounted_document(&midge, &request)
            .expect("ordinary read")
            .expect("row");

        // Assert
        assert!(declined.is_none());
        assert_eq!(visits, 0);
        assert_eq!(after, retained);
        assert_eq!(
            next.id(),
            if mode == CollectionStorageMode::RowStore {
                "b"
            } else {
                "a"
            }
        );
        drop((next, source));
        assert_eq!(owner.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_read_historical_projection_from_the_pinned_cursor_across_commits() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    put(&midge, "a", "first");
    put(&midge, "c", "old");
    midge
        .alter_collection_rename_column(TABLE, "label", "renamed")
        .expect("rename");
    let owner = TestRequest::default();
    let request = owner.context();
    let mut pinned = cursor(&midge);

    // Act
    let first = read(&mut pinned, &midge, 1, &request).expect("first");
    for (id, value) in [("b", "new"), ("c", "changed")] {
        midge
            .put_document(
                TABLE,
                Some(id.to_owned()),
                serde_json::json!({"renamed":value}),
            )
            .expect("commit");
    }
    let old = read(&mut pinned, &midge, 2, &request).expect("pinned");
    let fresh = read(&mut cursor(&midge), &midge, 3, &request).expect("new cursor");

    // Assert
    assert_eq!(
        first[0].document().payload,
        serde_json::json!({"label":"first"})
    );
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].id(), "c");
    assert_eq!(
        old[0].document().payload,
        serde_json::json!({"label":"old"})
    );
    assert_eq!(fresh.len(), 3);
    assert_eq!(fresh[1].document().payload["label"], "new");
    assert_eq!(fresh[2].document().payload["label"], "changed");
    drop((first, old, fresh, pinned));
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_prefer_an_active_column_over_a_shadowed_historical_name() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    put(&midge, "a", "old");
    midge
        .alter_collection_rename_column(TABLE, "label", "renamed")
        .expect("rename");
    midge
        .alter_collection_add_column(
            TABLE,
            FieldSchema {
                name: "label".into(),
                data_type: DataType::Text,
                nullable: true,
            },
        )
        .expect("shadow alias");
    midge
        .put_document(
            TABLE,
            Some("b".to_owned()),
            serde_json::json!({"renamed":"alias", "label":"active"}),
        )
        .expect("current row");
    let owner = TestRequest::default();

    // Act
    let rows = read(&mut cursor(&midge), &midge, 2, &owner.context()).expect("projection");

    // Assert
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].document().payload, serde_json::json!({}));
    assert_eq!(
        rows[1].document().payload,
        serde_json::json!({"label":"active"})
    );
    drop(rows);
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

#[test]
fn should_interrupt_before_decoding_a_later_entry() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    put(&midge, "a", "accepted");
    let schema = midge.row_schema(TABLE).expect("schema");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "b"),
            &[u8::MAX],
        )
        .expect("invalid row");
    let mut owner = TestRequest::default();
    let mut source = cursor(&midge);
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    owner.deadline = Some(Instant::now());
    let expired = read(&mut source, &midge, 2, &owner.context());
    let untouched = midge.query_scan_entries_for_diagnostics();
    owner.deadline = None;
    set_query_scan_cancellation_after_entries(Some(2));
    let cancelled = read(&mut source, &midge, 2, &owner.context());
    set_query_scan_cancellation_after_entries(None);

    // Assert
    assert!(matches!(expired, Err(CassieError::DeadlineExceeded)));
    assert_eq!(untouched, before);
    assert!(matches!(cancelled, Err(CassieError::QueryCanceled)));
    assert_eq!(midge.query_scan_entries_for_diagnostics() - before, 2);
    assert_eq!(
        owner.current_query_memory_bytes(),
        Midge::row_key(schema.relation_id, "a").len()
    );
    drop(source);
    assert_eq!(owner.current_query_memory_bytes(), 0);
}

fn budget(limit: usize, shared: bool) -> (RequestMemory, RequestMemory) {
    let pool = RequestMemory::new(limit);
    let request = if shared {
        RequestMemory::with_shared_budget(usize::MAX, &pool)
    } else {
        RequestMemory::new(limit)
    };
    (request, pool)
}

fn context(memory: &RequestMemory) -> StorageRequestContext<'static> {
    StorageRequestContext::new(
        None,
        Interruption::new(None, &RequestCancellation::new()),
        memory,
    )
}

#[test]
fn should_refuse_an_unadmitted_page_before_decoding_the_invalid_last_row() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    put(&midge, "a", "narrow");
    let schema = midge.row_schema(TABLE).expect("schema");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "b"),
            &[u8::MAX; 8192],
        )
        .expect("wide malformed row");
    for shared in [false, true] {
        let (memory, pool) = budget(4096, shared);
        let before = midge.query_scan_entries_for_diagnostics();

        // Act
        let result = read(&mut cursor(&midge), &midge, 2, &context(&memory));

        // Assert
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
        assert_eq!(midge.query_scan_entries_for_diagnostics() - before, 2);
        assert_eq!(memory.budget_refusal_revision(), 1);
        assert_eq!(memory.current_bytes(), 0);
        assert_eq!(pool.current_bytes(), 0);
    }
}

fn read_after_long_key(
    midge: &Midge,
    memory: &RequestMemory,
    batched: bool,
) -> Result<Vec<AccountedDocument>, CassieError> {
    let request = context(memory);
    let mut source = cursor(midge);
    let first = source.next_accounted_document(midge, &request)?;
    assert_eq!(first.expect("first").id(), "0");
    // The first scan ends at the long key, so the next one starts after it.
    let long = source.next_accounted_document(midge, &request)?;
    assert_eq!(long.expect("long key").id().len(), 1024);
    if batched {
        read(&mut source, midge, 2, &request)
    } else {
        Ok(vec![
            source.next_accounted_document(midge, &request)?.expect("b"),
            source.next_accounted_document(midge, &request)?.expect("c"),
        ])
    }
}

#[test]
fn should_release_only_the_temporary_resume_key_before_a_wider_later_row() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore);
    let long_key = "a".repeat(1024);
    put(&midge, "0", "first");
    put(&midge, &long_key, "second");
    put(&midge, "b", "narrow");
    put(&midge, "c", &"x".repeat(8192));
    let reference = RequestMemory::new(64 * 1024);
    let ordinary = read_after_long_key(&midge, &reference, false).expect("single reads");
    // At c's decode both paths owe the open scan's prefix and c's key, but no
    // longer the long key the scan started after.
    let required = reference.peak_bytes();
    let with_resume_key = required + long_key.len();
    for shared in [false, true] {
        for limit in [with_resume_key, required, required - 1] {
            let (memory, pool) = budget(limit, shared);

            // Act
            let result = read_after_long_key(&midge, &memory, true);

            // Assert
            if limit == required - 1 {
                assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
                assert_eq!(memory.budget_refusal_revision(), 1);
            } else {
                let page = result.expect("same or smaller allowance");
                assert_eq!(page.len(), 2);
                assert_eq!(page[0].id(), "b");
                assert_eq!(page[1].id(), "c");
                assert_eq!(page[1].document().payload, ordinary[1].document().payload);
                assert_eq!(
                    memory.current_bytes(),
                    page[0].accounted_bytes() + page[1].accounted_bytes()
                );
                assert_eq!(memory.peak_bytes(), required);
                assert_eq!(memory.budget_refusal_revision(), 0);
            }
            assert_eq!(memory.current_bytes(), 0);
            assert_eq!(pool.current_bytes(), 0);
        }
    }
    drop(ordinary);
    assert_eq!(reference.current_bytes(), 0);
}
