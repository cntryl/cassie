use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use cassie_core::request::RequestCancellation;

use super::{CassieError, Midge};
use crate::adapter::NativePublicationControlScope;

type FenceObserver = Box<dyn FnOnce(u64)>;

thread_local! {
    static BEFORE_FENCE: RefCell<Option<FenceObserver>> = const { RefCell::new(None) };
}

pub(super) fn observe_before_fence(sequence: u64) {
    if let Some(observe) = BEFORE_FENCE.with(RefCell::take) {
        observe(sequence);
    }
}

#[test]
fn should_leave_cloud_families_uncreated_when_create_intent_fences_are_interrupted() {
    // Arrange
    let (cache, midge) = cloud_fixture();

    // Act
    let (default, default_sequence) = interrupt_at_fence(|| midge.bootstrap_families());
    let default_family_count = count_physical_databases(&midge);
    midge
        .bootstrap_families()
        .expect("complete the default database");

    let (create, create_sequence) = interrupt_at_fence(|| midge.create_database("pending", None));
    let create_family_count = count_physical_databases(&midge);
    let (restore, restore_sequence) =
        interrupt_at_fence(|| midge.stage_database_family("restored"));
    let restore_family_count = count_physical_databases(&midge);

    // Assert
    assert!(matches!(default, Err(CassieError::QueryCanceled)));
    assert!(matches!(create, Err(CassieError::QueryCanceled)));
    assert!(matches!(restore, Err(CassieError::QueryCanceled)));
    assert!(default_sequence.is_some_and(|sequence| sequence > 0));
    assert!(default_sequence < create_sequence && create_sequence < restore_sequence);
    assert_eq!(default_family_count, 0);
    assert_eq!(create_family_count, 1);
    assert_eq!(restore_family_count, 1);
    close_cloud(midge);
    std::fs::remove_dir_all(cache).expect("clean the cloud fixture");
}

#[test]
fn should_retain_the_cloud_family_when_the_catalog_retirement_fence_is_interrupted() {
    // Arrange
    let (cache, midge) = cloud_fixture();
    let name = "retiring";
    midge.create_database(name, None).expect("create database");
    let family = midge.database_family(name).expect("registered family");

    // Act
    let (result, catalog_sequence) = interrupt_at_fence(|| midge.drop_database(name));
    let native_family = midge.engine.get_column_family(family.name());
    let registered = midge.database_family(name);
    let write_admission = midge
        .publication
        .family(family.id())
        .with_current_operation(|| Ok(()));

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(catalog_sequence.is_some_and(|sequence| sequence > 0));
    assert!(matches!(registered, Err(CassieError::NotFound(_))));
    assert_eq!(
        native_family.expect("native family remains").id(),
        family.id()
    );
    assert!(matches!(write_admission, Err(CassieError::Unsupported(_))));

    close_cloud(midge);
    let reopened = Midge::new_cloud_simulated_for_test(&cache, "postgres", false)
        .expect("reopen cloud fixture");
    reopened
        .bootstrap_families()
        .expect("complete interrupted retirement");
    assert!(reopened.engine.get_column_family(family.name()).is_none());
    close_cloud(reopened);
    std::fs::remove_dir_all(cache).expect("clean the cloud fixture");
}

fn interrupt_at_fence<T>(
    operation: impl FnOnce() -> Result<T, CassieError>,
) -> (Result<T, CassieError>, Option<u64>) {
    let cancellation = RequestCancellation::new();
    let interrupt = cancellation.clone();
    let sequence = Rc::new(Cell::new(None));
    let observed = Rc::clone(&sequence);
    BEFORE_FENCE.with(|slot| {
        slot.replace(Some(Box::new(move |target| {
            observed.set(Some(target));
            interrupt.cancel();
        })));
    });
    let _scope = NativePublicationControlScope::enter_for_replay(&cancellation);
    let result = operation();
    drop(BEFORE_FENCE.with(RefCell::take));
    (result, sequence.get())
}

fn count_physical_databases(midge: &Midge) -> usize {
    midge
        .physical_family_names_for_test()
        .expect("native family inventory")
        .iter()
        .filter(|name| name.starts_with("db-"))
        .count()
}

fn cloud_fixture() -> (PathBuf, Midge) {
    let cache =
        std::env::temp_dir().join(format!("cassie-cloud-lifecycle-{}", uuid::Uuid::new_v4()));
    let midge =
        Midge::new_cloud_simulated_for_test(&cache, "postgres", false).expect("open cloud fixture");
    (cache, midge)
}

fn close_cloud(midge: Midge) {
    Arc::new(midge)
        .shutdown_owned_for_test(Duration::from_secs(30))
        .expect("stop the cloud fixture");
}
