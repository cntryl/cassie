use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use super::Cassie;
use crate::config::CassieRuntimeConfig;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;

const DATABASE: &str = "create_publication_race";
const PUBLIC_SCHEMA: &str = "create_publication_race.public";
const CREATE: &str = "CREATE DATABASE create_publication_race";
const DROP: &str = "DROP DATABASE create_publication_race";
const CREATE_IF_MISSING: &str = "CREATE DATABASE IF NOT EXISTS create_publication_race";
const DROP_IF_PRESENT: &str = "DROP DATABASE IF EXISTS create_publication_race";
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
fn should_reject_late_graph_publication_for_a_replaced_database() {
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

#[test]
fn should_finish_registration_of_the_durable_owner_on_conditional_create() {
    // Arrange
    let directory = RetryDirectory::new();
    let cassie = local_fixture(&directory.0);
    let owner = cancel_create_after_public_namespace(&cassie);
    let public_id = cassie
        .midge
        .namespace_metadata(PUBLIC_SCHEMA)
        .unwrap()
        .expect("original durable public namespace")
        .object_id;
    let root = cassie.create_session("root", None);

    // Act
    cassie
        .execute_sql(&root, CREATE_IF_MISSING, vec![])
        .expect("complete prior create");
    let live_owner = cassie.catalog.get_database(DATABASE);
    let live_public = cassie.catalog.get_namespace(PUBLIC_SCHEMA);
    let graph_name = crate::catalog::graph_schema::graph_schema_namespace(DATABASE);
    let live_graph = cassie.catalog.get_namespace(&graph_name);
    let durable_graph = cassie.midge.namespace_metadata(&graph_name).unwrap();
    cassie.shutdown();
    drop(cassie);
    let reopened = local_fixture(&directory.0);

    // Assert
    assert_eq!(live_owner.as_ref(), Some(&owner));
    assert_eq!(
        live_public.expect("live public namespace").object_id,
        public_id
    );
    let graph_id = live_graph.expect("live graph namespace").object_id;
    assert_eq!(
        durable_graph.expect("durable graph namespace").object_id,
        graph_id
    );
    assert_current_database(&reopened, &owner);
    assert_eq!(
        reopened
            .catalog
            .get_namespace(PUBLIC_SCHEMA)
            .unwrap()
            .object_id,
        public_id
    );
    assert_eq!(
        reopened
            .catalog
            .get_namespace(&graph_name)
            .unwrap()
            .object_id,
        graph_id
    );
}

#[test]
fn should_retire_a_durable_only_owner_on_conditional_drop() {
    // Arrange
    let directory = RetryDirectory::new();
    let cassie = local_fixture(&directory.0);
    let owner = cancel_create_after_public_namespace(&cassie);
    let root = cassie.create_session("root", None);

    // Act
    cassie
        .execute_sql(&root, DROP_IF_PRESENT, vec![])
        .expect("retire the durable owner");
    let durable_owner = cassie.midge.get_database(DATABASE).unwrap();
    let live_owner = cassie.catalog.get_database(DATABASE);
    let live_public = cassie.catalog.get_namespace(PUBLIC_SCHEMA);
    cassie.shutdown();
    drop(cassie);
    let reopened = local_fixture(&directory.0);

    // Assert
    assert_eq!(durable_owner, None);
    assert_eq!(live_owner, None);
    assert!(live_public.is_none());
    assert_eq!(reopened.midge.get_database(DATABASE).unwrap(), None);
    assert_eq!(reopened.catalog.get_database(DATABASE), None);
    assert!(!reopened.catalog.namespace_exists(PUBLIC_SCHEMA));
    assert!(!reopened
        .midge
        .physical_family_names_for_test()
        .unwrap()
        .contains(&owner.physical_family));
}

#[test]
fn should_reject_conditional_drop_of_a_nonempty_durable_only_owner() {
    // Arrange
    const OCCUPIED: &str = "create_publication_race.retained_schema";
    let cassie = fixture();
    let owner = cancel_create_after_public_namespace(&cassie);
    let namespace = cassie
        .midge
        .create_namespace(OCCUPIED)
        .expect("durable-only user namespace");
    let root = cassie.create_session("root", None);

    // Act
    let drop = cassie.execute_sql(&root, DROP_IF_PRESENT, vec![]);

    // Assert
    assert!(drop.is_err_and(|error| error.to_string().contains("is not empty")));
    assert_eq!(cassie.midge.get_database(DATABASE).unwrap(), Some(owner));
    assert!(!cassie.catalog.database_exists(DATABASE));
    assert_eq!(
        cassie
            .midge
            .namespace_metadata(OCCUPIED)
            .unwrap()
            .unwrap()
            .object_id,
        namespace.object_id
    );
}

#[test]
fn should_remove_retired_extension_metadata_before_reusing_the_database_name() {
    // Arrange
    let cassie = fixture();
    let root = cassie.create_session("root", None);
    cassie.execute_sql(&root, CREATE, vec![]).unwrap();
    let retired = cassie.midge.get_database(DATABASE).unwrap().unwrap();
    let retired_session = cassie.create_session("root", Some(DATABASE.to_owned()));
    for session in [&root, &retired_session] {
        cassie
            .execute_sql(session, "CREATE EXTENSION pgcrypto", vec![])
            .unwrap();
    }
    let peer = cassie
        .catalog
        .get_extension("postgres", "pgcrypto")
        .unwrap();
    let removed = cassie.catalog.get_extension(DATABASE, "pgcrypto").unwrap();
    assert_ne!(peer.object_id, removed.object_id);

    // Act
    cassie.execute_sql(&root, DROP_IF_PRESENT, vec![]).unwrap();
    cassie.execute_sql(&root, CREATE, vec![]).unwrap();

    // Assert
    let replacement = cassie.midge.get_database(DATABASE).unwrap().unwrap();
    assert_ne!(retired.physical_family, replacement.physical_family);
    assert_eq!(
        cassie.midge.list_extensions().unwrap().as_slice(),
        std::slice::from_ref(&peer)
    );
    assert_eq!(cassie.catalog.get_extension(DATABASE, "pgcrypto"), None);
    assert_eq!(
        cassie.catalog.get_extension("postgres", "pgcrypto"),
        Some(peer)
    );
    let replacement_session = cassie.create_session("root", Some(DATABASE.to_owned()));
    assert!(cassie
        .execute_sql(
            &replacement_session,
            "SELECT digest('hello', 'sha256')",
            vec![]
        )
        .is_err());
}

struct RetryDirectory(PathBuf);

impl RetryDirectory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cassie-canceled-create-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for RetryDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn local_fixture(path: &Path) -> Cassie {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
        .expect("local database fixture");
    cassie.startup().expect("initialize database fixture");
    cassie
}

fn cancel_create_after_public_namespace(cassie: &Cassie) -> crate::catalog::DatabaseMeta {
    let cancellation = QueryCancellationHandle::new();
    let (created, ()) = with_paused_create(
        cassie,
        CreatePhase::PublicNamespacePrepared,
        &cancellation,
        || {
            cancellation.cancel();
        },
    );
    assert!(matches!(created, Err(CassieError::QueryCanceled)));
    assert!(!cassie.catalog.database_exists(DATABASE));
    assert!(!cassie.catalog.namespace_exists(PUBLIC_SCHEMA));
    cassie
        .midge
        .get_database(DATABASE)
        .unwrap()
        .expect("canceled create's durable owner")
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
