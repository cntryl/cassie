use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Instant;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use serde_json::json;

use super::{
    CassieSession, CollectionChanges, KeyDefinition, StagedRowCursor, TransactionRowChange,
};
use crate::config::CassieRuntimeLimits;
use crate::types::DataType;

type Model = BTreeMap<String, TransactionRowChange>;

/// A small deterministic generator, so a failure can be repeated.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, below: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        u32::try_from(self.0 >> 33).expect("31 bits") % below
    }
}

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn upsert(payload: &serde_json::Value) -> TransactionRowChange {
    TransactionRowChange::upsert(payload).expect("packed row")
}

fn row(code: u32) -> TransactionRowChange {
    upsert(&json!({"code": code, "note": "staged"}))
}

fn staged(rows: u32, controls: Option<&QueryExecutionControls>) -> Arc<CollectionChanges> {
    let mut changes = Arc::new(CollectionChanges::default());
    for number in 0..rows {
        CollectionChanges::make_mut(&mut changes, controls)
            .expect("own version")
            .insert(format!("row-{number:04}"), row(number), controls)
            .expect("stage row");
    }
    changes
}

fn first_with_code(model: &Model, code: u32, except: &str) -> Option<String> {
    model
        .iter()
        .find(|(id, change)| {
            id.as_str() != except
                && matches!(change, TransactionRowChange::Upsert(payload) if payload.unpack()["code"] == code)
        })
        .map(|(id, _)| id.clone())
}

fn differing_ids(model: &Model, base: &Model) -> Vec<String> {
    let mut ids = model.keys().chain(base.keys()).collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ids.into_iter()
        .filter(|id| model.get(*id) != base.get(*id))
        .cloned()
        .collect()
}

#[test]
fn should_agree_with_a_map_through_versions_of_random_writes() {
    // Arrange
    let controls = controls(64 * 1024 * 1024);
    let key = KeyDefinition::of_column("code", DataType::Int);
    let mut random = Sequence(7);
    let mut rows = Arc::new(CollectionChanges::default());
    let mut model = Model::new();
    let mut previous = (Arc::clone(&rows), model.clone());

    for step in 1..=6_000 {
        // Act
        let id = format!("row-{:03}", random.next(400));
        let own = CollectionChanges::make_mut(&mut rows, Some(&controls)).expect("own version");
        let change = match random.next(6) {
            0 => None,
            1 => Some(TransactionRowChange::Delete),
            _ => Some(row(random.next(150))),
        };
        if let Some(change) = change {
            own.insert(id.clone(), change.clone(), Some(&controls))
                .expect("stage row");
            model.insert(id.clone(), change);
        } else {
            own.remove(&id).expect("unstage row");
            model.remove(&id);
        }
        let code = random.next(150);
        let wanted = key
            .key_of(&json!({"code": code}))
            .expect("derive key")
            .expect("key of a value");
        let found = rows
            .row_with_key(&key, &wanted, Some(&id))
            .expect("find row by key");

        // Assert
        assert_eq!(found, first_with_code(&model, code, &id), "step {step}");
        if step % 500 == 0 {
            let mut changed = Vec::new();
            rows.try_for_each_difference(&previous.0, |id| {
                changed.push(id.to_owned());
                Ok::<(), Infallible>(())
            })
            .expect("infallible visitor");
            assert_eq!(changed, differing_ids(&model, &previous.1), "step {step}");
            assert!(rows.iter().eq(model.iter()), "step {step}");
            assert!(previous.0.iter().eq(previous.1.iter()), "step {step}");
            previous = (Arc::clone(&rows), model.clone());
        }
    }
}

#[test]
fn should_copy_only_the_written_row_when_a_version_is_shared() {
    // Arrange
    let mut rows = staged(1_000, None);
    let before = Arc::clone(&rows);

    // Act
    CollectionChanges::make_mut(&mut rows, None)
        .expect("own version")
        .insert("row-0500".to_owned(), TransactionRowChange::Delete, None)
        .expect("stage delete");
    let copied = before
        .rows
        .iter()
        .zip(rows.rows.iter())
        .filter(|(before, after)| !Arc::ptr_eq(before, after))
        .count();

    // Assert
    assert_eq!(rows.len(), before.len());
    assert_eq!(copied, 1);
}

#[test]
fn should_count_how_often_a_proposed_row_was_staged() {
    // Arrange
    let mut rows = staged(2, None);
    let mut other = staged(2, None);
    let own = CollectionChanges::make_mut(&mut rows, None).expect("own version");
    own.insert_proposal("row-0005".to_owned(), &json!({"code": 5}), None)
        .expect("stage proposal");
    own.insert("row-0001".to_owned(), row(7), None)
        .expect("stage another row");
    let proposed = own.proposal_version("row-0005");

    // Act
    own.insert("row-0005".to_owned(), row(6), None)
        .expect("stage change");
    let changed = own.proposal_version("row-0005");
    CollectionChanges::make_mut(&mut other, None)
        .expect("other version")
        .copy_row_from(&rows, "row-0005", None)
        .expect("copy row");
    CollectionChanges::make_mut(&mut rows, None)
        .expect("own version")
        .insert("row-0005".to_owned(), TransactionRowChange::Delete, None)
        .expect("stage delete");

    // Assert
    assert_eq!((proposed, changed), (1, 2));
    assert_eq!(rows.proposal_version("row-0005"), 3);
    assert_eq!(other.proposal_version("row-0005"), 2);
    assert_eq!(rows.proposal_version("row-0001"), 0);
}

#[test]
fn should_reserve_what_each_version_can_keep_alive() {
    // Arrange
    let controls = controls(64 * 1024 * 1024);
    let _scope = crate::midge::adapter::PublicationControlScope::enter(Some(&controls));
    let key = KeyDefinition::of_column("code", DataType::Int);
    let wanted = key
        .key_of(&json!({"code": 7}))
        .expect("derive key")
        .expect("key of a value");
    let key_bytes = controls.current_query_memory_bytes();

    // Act
    let mut rows = staged(300, Some(&controls));
    let staged_bytes = controls.current_query_memory_bytes() - key_bytes;
    let retained_bytes = rows.retained_bytes().expect("size of the rows");
    let found = rows.row_with_key(&key, &wanted, None).expect("find row");
    let ordered_bytes = controls.current_query_memory_bytes() - key_bytes;
    let before = Arc::clone(&rows);
    CollectionChanges::make_mut(&mut rows, Some(&controls))
        .expect("own version")
        .remove("row-0001")
        .expect("unstage row");
    let shared_bytes = controls.current_query_memory_bytes() - key_bytes;
    drop(before);
    let final_bytes = controls.current_query_memory_bytes() - key_bytes;
    drop(rows);
    drop(wanted);

    // Assert
    assert_eq!(found.as_deref(), Some("row-0007"));
    assert_eq!(staged_bytes, retained_bytes);
    assert!(
        ordered_bytes > staged_bytes,
        "the key order is retained too"
    );
    assert!(
        shared_bytes > staged_bytes + final_bytes,
        "both versions are reserved"
    );
    assert!(final_bytes < ordered_bytes);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_keep_staged_rows_when_another_one_exceeds_the_budget() {
    // Arrange
    let controls = controls(8 * 1024);
    let mut rows = staged(2, Some(&controls));
    let reserved = controls.current_query_memory_bytes();
    let large = upsert(&json!({"note": "x".repeat(16 * 1024)}));

    // Act
    let refused = CollectionChanges::make_mut(&mut rows, Some(&controls))
        .expect("own version")
        .insert("row-0009".to_owned(), large, Some(&controls));

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["row-0000", "row-0001"]);
    assert_eq!(controls.current_query_memory_bytes(), reserved);
}

#[test]
fn should_rename_a_column_only_in_the_new_version() {
    // Arrange
    let mut before = staged(100, None);
    CollectionChanges::make_mut(&mut before, None)
        .expect("own version")
        .insert("row-0003".to_owned(), TransactionRowChange::Delete, None)
        .expect("stage delete");

    // Act
    let after = before
        .with_renamed_column("code", "number", None)
        .expect("rename column");

    // Assert
    assert_eq!(
        after.get("row-0002"),
        Some(&upsert(&json!({"number": 2, "note": "staged"})))
    );
    assert_eq!(after.get("row-0003"), Some(&TransactionRowChange::Delete));
    assert_eq!(before.get("row-0002"), Some(&row(2)));
    assert_eq!(after.len(), before.len());
}

#[test]
fn should_walk_the_rows_that_were_staged_when_the_cursor_opened() {
    // Arrange
    let session = CassieSession::new("postgres".to_owned(), None);
    session.begin_transaction(None).expect("begin transaction");
    for number in [3, 1, 2] {
        session
            .stage_document_write("items", format!("row-{number}"), &json!({"code": number}))
            .expect("stage row");
    }
    session
        .stage_document_delete("items", "row-2".to_owned())
        .expect("stage delete");
    let mut cursor = StagedRowCursor::open(Some(&session), "items", &controls(1024 * 1024))
        .expect("open cursor");
    session
        .stage_document_write("items", "row-4".to_owned(), &json!({"code": 4}))
        .expect("stage later row");

    // Act
    let mut walked = Vec::new();
    while let Some(next) = cursor.peek_id().map(str::to_owned) {
        let taken = cursor
            .take_next(|id, payload| (id.to_owned(), payload.map(|row| row.unpack().into_owned())));
        walked.push((next, taken.expect("pending row")));
    }

    // Assert
    let expected = [
        ("row-1", Some(json!({"code": 1}))),
        ("row-2", None),
        ("row-3", Some(json!({"code": 3}))),
    ]
    .map(|(id, payload)| (id.to_owned(), (id.to_owned(), payload)));
    assert_eq!(walked, expected);
    assert!(!cursor.has_pending());
    assert_eq!(cursor.changes().len(), 3);
}
