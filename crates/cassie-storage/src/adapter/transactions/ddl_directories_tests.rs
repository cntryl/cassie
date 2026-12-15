//! Admission and atomicity of the two transactional DDL directories.

use super::*;
use crate::adapter::StorageFamily;
use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};

fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("database family");
    midge
}

fn mutation(before: &[u8], staged: &[u8]) -> StorageMutation {
    StorageMutation {
        value: Some(staged.to_vec()),
        expected: ExpectedStorageValue::Present(before.to_vec()),
        ttl_seconds: None,
    }
}

fn request(budget: usize) -> StorageRequestContext<'static> {
    StorageRequestContext::new(
        None,
        Interruption::new(None, &RequestCancellation::new()),
        &RequestMemory::new(budget),
    )
}

fn retained(change: &StorageMutation) -> usize {
    let ExpectedStorageValue::Present(expected) = &change.expected else {
        panic!("expected a tracked latest directory");
    };
    change.value.as_ref().expect("replacement").capacity() + expected.capacity()
}

#[test]
fn should_admit_typed_directory_rebase_at_its_exact_budget() {
    // Arrange
    let midge = fixture();
    let collections = Midge::collections_key();
    let namespaces = Midge::namespaces_key();
    let object = Midge::namespace_key("postgres.private");
    let before = br#"["postgres.projectors.existing"]"#;
    let staged = br#"["postgres.projectors.existing","postgres.projectors.created"]"#;
    let latest = br#" [ "postgres.projectors.existing", "postgres.projectors.peer" ] "#;
    let mut original = StorageOverlay::default();
    original
        .changes
        .insert(collections.clone(), mutation(before, staged));
    original
        .changes
        .insert(namespaces.clone(), mutation(b"[]", br#"["private"]"#));
    original
        .changes
        .insert(object.clone(), mutation(b"original", b"pending"));
    midge
        .raw_put(StorageFamily::Data, &collections, latest)
        .expect("live collections");
    midge
        .raw_put(StorageFamily::Data, &namespaces, br#"["peer"]"#)
        .expect("live namespaces");
    let probe = request(usize::MAX);
    midge
        .rebase_transactional_ddl_directories("postgres", &mut original.clone(), &probe)
        .expect("measure the required reservation");
    let required = probe.memory().peak_bytes();
    let exact = request(required);
    let short = request(required - 1);
    let mut admitted = original.clone();
    let mut refused = original.clone();

    // Act
    let lease = midge
        .rebase_transactional_ddl_directories("postgres", &mut admitted, &exact)
        .expect("exact budget");
    let failure = midge.rebase_transactional_ddl_directories("postgres", &mut refused, &short);

    // Assert
    let generic = cassie_core::request::accounted::json::serialized_decode_bytes(
        before.len() + staged.len() + latest.len(),
    )
    .expect("generic JSON bound");
    assert!(required < generic);
    let tables = &admitted.changes[&collections];
    let schemas = &admitted.changes[&namespaces];
    let merged = br#"["postgres.projectors.created","postgres.projectors.existing","postgres.projectors.peer"]"#;
    assert_eq!(tables, &mutation(latest, merged));
    assert_eq!(schemas, &mutation(br#"["peer"]"#, br#"["peer","private"]"#));
    assert_eq!(admitted.changes[&object], original.changes[&object]);
    assert_eq!(lease.bytes(), retained(tables) + retained(schemas));
    assert_eq!(exact.current_query_memory_bytes(), lease.bytes());
    drop((admitted, lease));
    assert_eq!(exact.current_query_memory_bytes(), 0);
    assert!(matches!(failure, Err(CassieError::ResourceLimit(_))));
    assert_eq!(refused, original);
    assert_eq!(short.current_query_memory_bytes(), 0);
}

#[test]
fn should_account_for_short_escaped_directory_members() {
    // Arrange
    let midge = fixture();
    let key = Midge::collections_key();
    let cases = [
        (
            mutation(b"[]", b"[]"),
            b" [ ] ".as_slice(),
            b"[]".as_slice(),
        ),
        (
            mutation(
                br#"["old"]"#,
                br#"["a","b","c","d","e","f","g","h","i","j","k","l","","\u0000","\""]"#,
            ),
            br#" ["old","\u007a"] "#.as_slice(),
            br#"["","\u0000","\"","a","b","c","d","e","f","g","h","i","j","k","l","z"]"#.as_slice(),
        ),
    ];

    // Act
    for (staged, latest, expected) in cases {
        midge
            .raw_put(StorageFamily::Data, &key, latest)
            .expect("live directory");
        let mut overlay = StorageOverlay::default();
        overlay.changes.insert(key.clone(), staged);
        let controls = request(usize::MAX);
        let lease = midge
            .rebase_transactional_ddl_directories("postgres", &mut overlay, &controls)
            .expect("rebase the flat string list");

        // Assert
        let replacement = &overlay.changes[&key];
        assert_eq!(replacement, &mutation(latest, expected));
        assert_eq!(lease.bytes(), retained(replacement));
        assert!(lease.bytes() <= controls.memory().peak_bytes());
    }
}

#[test]
fn should_preserve_the_overlay_on_a_malformed_second_directory() {
    // Arrange
    let midge = fixture();
    let collections = Midge::collections_key();
    let namespaces = Midge::namespaces_key();
    midge
        .raw_put(StorageFamily::Data, &collections, br#"["peer"]"#)
        .expect("live tables");
    let mut original = StorageOverlay::default();
    original
        .changes
        .insert(collections, mutation(b"[]", br#"["mine"]"#));
    original
        .changes
        .insert(namespaces.clone(), mutation(b"[]", br#"["new"]"#));
    let malformed: &[&[u8]] = &[
        br#""wrong root""#,
        br#"["a","b","unterminated"#,
        br#"["\u123X"]"#,
        b"[\"\xff\"]",
        br#"["\u1234",1.1e90]"#,
        br#"["a",{"key":[] }]"#,
    ];

    // Act
    for raw in malformed {
        midge
            .raw_put(StorageFamily::Data, &namespaces, raw)
            .expect("bad directory");
        let mut overlay = original.clone();
        let controls = request(usize::MAX);
        let result =
            midge.rebase_transactional_ddl_directories("postgres", &mut overlay, &controls);

        // Assert
        assert!(matches!(result, Err(CassieError::Parse(_))));
        assert_eq!(overlay, original);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_reject_overlapping_directory_membership_changes() {
    // Arrange
    let midge = fixture();
    let key = Midge::collections_key();
    midge
        .raw_put(StorageFamily::Data, &key, br#"["peer"]"#)
        .expect("latest membership");
    let conflicts = [
        mutation(b"[]", br#"["peer"]"#),
        mutation(br#"["dropped"]"#, b"[]"),
    ];

    // Act
    for change in conflicts {
        let mut overlay = StorageOverlay::default();
        overlay.changes.insert(key.clone(), change.clone());
        let controls = request(usize::MAX);
        let result =
            midge.rebase_transactional_ddl_directories("postgres", &mut overlay, &controls);

        // Assert
        assert!(matches!(
            result,
            Err(CassieError::Transaction {
                kind: TransactionErrorKind::SerializationFailure,
                ..
            })
        ));
        assert_eq!(overlay.changes[&key], change);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_leave_directory_preimages_untouched_on_cancellation() {
    // Arrange
    let midge = fixture();
    let mut overlay = StorageOverlay::default();
    overlay
        .changes
        .insert(Midge::collections_key(), mutation(b"[]", br#"["mine"]"#));
    let original = overlay.clone();
    let controls = request(usize::MAX);
    controls.interruption().cancellation().cancel();

    // Act
    let result = midge.rebase_transactional_ddl_directories("postgres", &mut overlay, &controls);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(overlay, original);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
