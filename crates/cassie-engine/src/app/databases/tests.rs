use std::cell::RefCell;
use std::sync::mpsc;
use std::time::Duration;

use super::{Cassie, CassieError};
use crate::config::CassieRuntimeConfig;
use crate::runtime::QueryCancellationHandle;

const DATABASE: &str = "create_publication_race";
const PUBLIC_SCHEMA: &str = "create_publication_race.public";
const CREATE: &str = "CREATE DATABASE create_publication_race";
const DROP: &str = "DROP DATABASE create_publication_race";
const HANG_GUARD: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CreatePhase {
    PublicNamespacePrepared,
    DatabaseRegistered,
}

type Pause = (CreatePhase, Box<dyn FnOnce()>);

thread_local! {
    static CREATE_PAUSE: RefCell<Option<Pause>> = const { RefCell::new(None) };
}

pub(super) fn pause_create_at(phase: CreatePhase) {
    let pause = CREATE_PAUSE.with(|slot| slot.borrow_mut().take_if(|(next, _)| *next == phase));
    if let Some((_, pause)) = pause {
        pause();
    }
}

#[test]
fn should_reject_late_database_registration_after_storage_retirement() {
    // Arrange
    let cassie = fixture();

    // Act
    let (created, ()) = with_paused_create(
        &cassie,
        CreatePhase::PublicNamespacePrepared,
        &QueryCancellationHandle::new(),
        || {
            assert!(cassie
                .midge
                .namespace_metadata(PUBLIC_SCHEMA)
                .unwrap()
                .is_some());
            cassie
                .midge
                .drop_database(DATABASE)
                .expect("retire the unpublished SQL owner");
        },
    );

    // Assert
    assert!(matches!(created, Err(CassieError::NotFound(_))));
    assert!(cassie.midge.get_database(DATABASE).unwrap().is_none());
    assert!(!cassie.catalog.database_exists(DATABASE));
    assert!(!cassie.catalog.namespace_exists(PUBLIC_SCHEMA));
    assert!(cassie.ensure_database_exists(DATABASE).is_err());
}

#[test]
fn should_retain_a_same_name_replacement_when_an_older_create_resumes_registration() {
    // Arrange
    let cassie = fixture();
    let replacement_session = cassie.create_session("root", None);

    // Act
    let (created, replacement) = with_paused_create(
        &cassie,
        CreatePhase::PublicNamespacePrepared,
        &QueryCancellationHandle::new(),
        || {
            let retired = cassie.midge.get_database(DATABASE).unwrap().unwrap();
            cassie.midge.drop_database(DATABASE).unwrap();
            cassie
                .execute_sql(&replacement_session, CREATE, Vec::new())
                .unwrap();
            let replacement = cassie.midge.get_database(DATABASE).unwrap().unwrap();
            assert_ne!(retired.physical_family, replacement.physical_family);
            replacement
        },
    );

    // Assert
    assert!(matches!(created, Err(CassieError::NotFound(_))));
    assert_current_database(&cassie, &replacement);
}

#[test]
fn should_reject_late_graph_publication_after_sql_drop_and_same_name_create() {
    // Arrange
    let cassie = fixture();
    let replacement_session = cassie.create_session("root", None);

    // Act
    let (created, replacement) = with_paused_create(
        &cassie,
        CreatePhase::DatabaseRegistered,
        &QueryCancellationHandle::new(),
        || {
            let retired = cassie.catalog.get_database(DATABASE).unwrap();
            cassie
                .execute_sql(&replacement_session, DROP, Vec::new())
                .unwrap();
            cassie
                .execute_sql(&replacement_session, CREATE, Vec::new())
                .unwrap();
            let replacement = cassie.midge.get_database(DATABASE).unwrap().unwrap();
            assert_ne!(retired.physical_family, replacement.physical_family);
            replacement
        },
    );

    // Assert
    assert!(matches!(created, Err(CassieError::NotFound(_))));
    assert_current_database(&cassie, &replacement);
}

#[test]
fn should_keep_a_canceled_create_from_registering_its_live_catalog() {
    // Arrange
    let cassie = fixture();
    let cancellation = QueryCancellationHandle::new();

    // Act
    let (created, ()) = with_paused_create(
        &cassie,
        CreatePhase::PublicNamespacePrepared,
        &cancellation,
        || {
            cancellation.cancel();
        },
    );

    // Assert
    assert!(matches!(created, Err(CassieError::QueryCanceled)));
    assert!(cassie.midge.get_database(DATABASE).unwrap().is_some());
    assert!(!cassie.catalog.database_exists(DATABASE));
    assert!(!cassie.catalog.namespace_exists(PUBLIC_SCHEMA));
}

fn fixture() -> Cassie {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie
        .startup()
        .expect("start the database creation fixture");
    cassie
}

fn with_paused_create<T>(
    cassie: &Cassie,
    phase: CreatePhase,
    cancellation: &QueryCancellationHandle,
    during: impl FnOnce() -> T,
) -> (Result<(), CassieError>, T) {
    let (reached, observed) = mpsc::sync_channel(1);
    let (resume, wait) = mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            CREATE_PAUSE.with(|slot| {
                slot.replace(Some((
                    phase,
                    Box::new(move || {
                        reached.send(()).unwrap();
                        wait.recv_timeout(HANG_GUARD)
                            .expect("resume the paused CREATE");
                    }),
                )));
            });
            let session = cassie.create_session("root", None);
            cassie
                .execute_sql_with_cancellation(&session, CREATE, Vec::new(), cancellation)
                .map(drop)
        });
        observed
            .recv_timeout(HANG_GUARD)
            .expect("CREATE reached the selected phase");
        let observation = during();
        resume.send(()).unwrap();
        (worker.join().expect("CREATE worker"), observation)
    })
}

fn assert_current_database(cassie: &Cassie, expected: &crate::catalog::DatabaseMeta) {
    assert_eq!(
        cassie.midge.get_database(DATABASE).unwrap().as_ref(),
        Some(expected)
    );
    assert_eq!(
        cassie.catalog.get_database(DATABASE).as_ref(),
        Some(expected)
    );
    assert_eq!(
        cassie.midge.database_family(DATABASE).unwrap().name(),
        expected.physical_family
    );
    let namespace = cassie.catalog.get_namespace(PUBLIC_SCHEMA).unwrap();
    let stored_namespace = cassie
        .midge
        .namespace_metadata(PUBLIC_SCHEMA)
        .unwrap()
        .unwrap();
    assert_eq!(namespace.object_id, stored_namespace.object_id);
    assert!(cassie.catalog.graph_descriptors(DATABASE).is_some());
    cassie
        .ensure_database_exists(DATABASE)
        .expect("admit the replacement database");
}
