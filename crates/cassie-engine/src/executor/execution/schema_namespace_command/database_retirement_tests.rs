use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

const DATABASE: &str = "retirement_test";
const PUBLIC_SCHEMA: &str = "retirement_test.public";

#[test]
fn should_retire_the_sql_database_catalog_when_physical_drop_is_canceled() {
    // Arrange
    let (cassie, session) = fixture();
    let family = cassie.midge.database_family(DATABASE).unwrap();
    let cancellation = QueryCancellationHandle::new();
    let interrupt = cancellation.clone();
    let catalog = cassie.catalog.clone();
    let _observer = Midge::observe_next_database_retirement_for_test(move || {
        assert!(!catalog.database_exists(DATABASE));
        assert!(!catalog.namespace_exists(PUBLIC_SCHEMA));
        interrupt.cancel();
    });

    // Act
    let result = cassie.execute_sql_with_cancellation(
        &session,
        "DROP DATABASE retirement_test",
        Vec::new(),
        &cancellation,
    );
    let retry = cassie.execute_sql(
        &session,
        "DROP DATABASE IF EXISTS retirement_test",
        Vec::new(),
    );

    // Assert
    assert_eq!(result.unwrap_err().sql_state(), "57014");
    assert!(cassie.midge.get_database(DATABASE).unwrap().is_none());
    assert!(!cassie.catalog.database_exists(DATABASE));
    assert!(!cassie.catalog.namespace_exists(PUBLIC_SCHEMA));
    assert!(cassie
        .midge
        .physical_family_names_for_test()
        .unwrap()
        .iter()
        .any(|name| name == family.name()));
    retry.expect("retired database is absent to DROP DATABASE IF EXISTS");
}

#[test]
fn should_keep_the_sql_database_catalog_when_retirement_is_rejected() {
    // Arrange
    let (cassie, session) = fixture();
    let owner = cassie.midge.get_database(DATABASE).unwrap().unwrap();
    let _native = cassie
        .midge
        .database_tx(DATABASE, cntryl_midge::TransactionMode::ReadWrite)
        .expect("issue a native writable handle before DROP");
    let _observer = Midge::observe_next_database_retirement_for_test(|| {
        panic!("a rejected retirement must never reach the retirement boundary")
    });

    // Act
    let result = cassie.execute_sql(&session, "DROP DATABASE retirement_test", Vec::new());

    // Assert
    assert!(matches!(result, Err(CassieError::Unsupported(_))));
    assert_eq!(
        cassie.midge.get_database(DATABASE).unwrap(),
        Some(owner.clone())
    );
    assert_eq!(cassie.catalog.get_database(DATABASE), Some(owner));
    assert!(cassie.catalog.namespace_exists(PUBLIC_SCHEMA));
}

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, "CREATE DATABASE retirement_test", Vec::new())
        .expect("create the database to be retired");
    (cassie, session)
}
