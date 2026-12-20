use super::{Cassie, RoleMeta};
use crate::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const ROLE: &str = "concurrent_reader";
const GRANT_FIRST: &str = "GRANT CONNECT ON DATABASE first_db TO concurrent_reader";
const GRANT_SECOND: &str = "GRANT CONNECT ON DATABASE second_db TO concurrent_reader";
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);

type RoleLookupHook = Box<dyn FnOnce()>;

thread_local! {
    static AFTER_LOOKUP: RefCell<Option<RoleLookupHook>> = const { RefCell::new(None) };
}

pub(super) fn pause_after_role_lookup() {
    let hook = AFTER_LOOKUP.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

struct RoleDirectory(PathBuf);

impl RoleDirectory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("cassie-connect-race-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for RoleDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(path: &Path) -> Cassie {
    let cassie = Cassie::new_local_with_data_dir_and_config(path, CassieRuntimeConfig::default())
        .expect("open local role fixture");
    cassie.startup().expect("start role fixture");
    cassie
}

fn fixture(path: &Path) -> Cassie {
    let cassie = open(path);
    for statement in [
        "CREATE DATABASE first_db",
        "CREATE DATABASE second_db",
        "CREATE ROLE concurrent_reader LOGIN PASSWORD 'concurrency-test-password'",
    ] {
        sql(&cassie, statement).expect("seed database grants");
    }
    cassie
}

fn sql(cassie: &Cassie, statement: &str) -> Result<(), CassieError> {
    let session = cassie.create_session("root", None);
    cassie.execute_sql(&session, statement, vec![]).map(|_| ())
}

fn observe_role(cassie: &Cassie) -> RoleMeta {
    let live = cassie.catalog.get_role(ROLE).expect("live reader role");
    let persisted = cassie
        .midge
        .get_role(ROLE)
        .expect("read durable reader role")
        .expect("durable reader role");
    assert_eq!(live, persisted);
    live
}

fn reopen_role(cassie: Cassie, directory: &RoleDirectory) -> RoleMeta {
    cassie.shutdown();
    drop(cassie);
    let reopened = open(&directory.0);
    let role = observe_role(&reopened);
    reopened.shutdown();
    role
}

fn interleave<T>(
    cassie: &Cassie,
    paused_statement: &str,
    other_operation: impl FnOnce() -> T,
) -> (Result<(), CassieError>, T) {
    thread::scope(|scope| {
        let (captured_tx, captured_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            AFTER_LOOKUP.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    captured_tx.send(()).expect("signal role read");
                    resume_rx
                        .recv_timeout(HANDOFF_TIMEOUT * 3)
                        .expect("release role update");
                }));
            });
            sql(cassie, paused_statement)
        });
        captured_rx
            .recv_timeout(HANDOFF_TIMEOUT)
            .expect("read role before competing update");
        let other = other_operation();
        resume_tx.send(()).expect("resume role update");
        (worker.join().expect("join role update"), other)
    })
}

#[test]
fn should_keep_both_concurrent_database_connect_grants() {
    // Arrange
    let directory = RoleDirectory::new();
    let cassie = fixture(&directory.0);

    // Act
    let (first, ()) = interleave(&cassie, GRANT_FIRST, || {
        sql(&cassie, GRANT_SECOND).expect("grant second database");
    });
    first.expect("grant first database");
    let live = observe_role(&cassie);
    let reopened = reopen_role(cassie, &directory);

    // Assert
    assert!(live.can_access_database("first_db"), "{live:?}");
    assert!(live.can_access_database("second_db"), "{live:?}");
    assert_eq!(reopened, live);
}

#[test]
fn should_keep_a_connect_grant_given_a_concurrent_role_alteration() {
    // Arrange
    let directory = RoleDirectory::new();
    let cassie = fixture(&directory.0);

    // Act
    let (altered, ()) = interleave(&cassie, "ALTER ROLE concurrent_reader NOLOGIN", || {
        sql(&cassie, GRANT_FIRST).expect("grant first database");
    });
    altered.expect("disable role login");
    let live = observe_role(&cassie);
    let reopened = reopen_role(cassie, &directory);

    // Assert
    assert!(!live.can_login, "{live:?}");
    assert!(live.can_access_database("first_db"), "{live:?}");
    assert_eq!(reopened, live);
}

#[test]
fn should_keep_a_replacement_role_given_a_stale_connect_grant() {
    // Arrange
    let directory = RoleDirectory::new();
    let cassie = fixture(&directory.0);
    let retired = observe_role(&cassie);

    // Act
    let (grant, replacement) = interleave(&cassie, GRANT_FIRST, || {
        sql(&cassie, "DROP ROLE concurrent_reader").expect("drop original role");
        sql(&cassie, "CREATE ROLE concurrent_reader NOLOGIN").expect("replace role");
        observe_role(&cassie)
    });
    let live = observe_role(&cassie);
    let reopened = reopen_role(cassie, &directory);

    // Assert
    assert_ne!(replacement.object_id, retired.object_id);
    assert!(grant.is_err(), "stale grant succeeded: {grant:?}");
    assert_eq!(live, replacement);
    assert_eq!(reopened, replacement);
}
