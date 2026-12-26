//! Array values in the form that an earlier version stored.

use crate::support_sql_fixture::sql_fixture;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;

const TIME: &str = "2020-01-03 10:00:00+02";
const LEGACY_TYPED_INDEX_LAYOUT: &str = "cassie-midge-layout-v7-date-index-keys";

/// Refs #2293.
#[test]
fn should_refuse_a_time_that_a_unique_array_already_holds_as_text() {
    // Arrange
    let fixture = sql_fixture(
        "old-array-values",
        &["CREATE TABLE t (id INT, a TIMESTAMPTZ[] UNIQUE)"],
    );
    // An earlier version stored the text of ARRAY['...'] without converting it.
    let old_row = serde_json::json!({
        "id": 1,
        "a": {"$cassie_array_v1": {
            "version": 1,
            "dimensions": [{"length": 1, "lower_bound": 1}],
            "elements": [{"String": TIME}],
        }},
    });
    let midge = &fixture.cassie.midge;
    midge
        .put_document("t", Some("old".to_owned()), old_row)
        .expect("store the old row");

    // Act
    let inserted = fixture
        .execute(&format!(
            "INSERT INTO t VALUES (2, ARRAY['{TIME}']::TIMESTAMPTZ[])"
        ))
        .map(|result| result.command().to_owned())
        .map_err(|error| error.sql_state().to_owned());

    let different_bounds = fixture.execute(&format!(
        "INSERT INTO t VALUES (3, '[0:0]={{\"{TIME}\"}}'::TIMESTAMPTZ[])"
    ));
    let other_zone =
        fixture.execute("INSERT INTO t VALUES (4, ARRAY['2020-01-03 08:00:00+00']::TIMESTAMPTZ[])");

    // Assert
    assert!(different_bounds.is_ok());
    assert_eq!(other_zone.unwrap_err().sql_state(), "23505");
    let same = format!("SELECT count(*) FROM t WHERE a = ARRAY['{TIME}']::TIMESTAMPTZ[]");
    assert_eq!(
        (inserted, fixture.rows(&same)),
        (Err("23505".to_owned()), vec![vec![Value::Int64(1)]]),
        "(INSERT, rows with the same time)"
    );
}

/// Refs #2293.
#[test]
fn should_not_read_old_array_rows_without_a_unique_array_index_at_startup() {
    // Arrange
    let directory = IsolatedDataDir::new("old-array-values-no-unique-index");
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    {
        let cassie = Cassie::new_local_with_data_dir_and_config(directory.path(), config.clone())
            .expect("open local fixture");
        cassie
            .midge
            .require_storage_layout_version(LEGACY_TYPED_INDEX_LAYOUT)
            .expect("leave store at the earlier typed-index layout");
        cassie.startup().expect("first startup");
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE t (id INT, a TIMESTAMPTZ[])",
                vec![],
            )
            .expect("create table without a unique array index");
        let old_row = serde_json::json!({
            "id": 1,
            "a": {"$cassie_array_v1": {
                "version": 1,
                "dimensions": [{"length": 1, "lower_bound": 1}],
                "elements": [{"String": TIME}],
            }},
        });
        cassie
            .midge
            .put_document("t", Some("old".to_owned()), old_row)
            .expect("store an earlier-version array value");
        assert_eq!(
            cassie.midge.storage_layout_version().expect("layout"),
            LEGACY_TYPED_INDEX_LAYOUT
        );
        cassie.shutdown();
    }
    let restarted = Cassie::new_local_with_data_dir_and_config(directory.path(), config)
        .expect("reopen local fixture");
    let before = restarted.midge.query_scan_entries_for_diagnostics();

    // Act
    restarted.startup().expect("startup at the earlier layout");
    let row_reads = restarted.midge.query_scan_entries_for_diagnostics() - before;

    // Assert
    assert_eq!(row_reads, 0, "startup must skip rows without the unique array index");
    assert!(restarted
        .midge
        .get_document("t", "old")
        .expect("read the seeded document")
        .is_some());
    restarted.shutdown();
}
