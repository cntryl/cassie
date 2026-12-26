//! Array values in the form that an earlier version stored.

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;

const TIME: &str = "2020-01-03 10:00:00+02";
const LEGACY_TYPED_INDEX_LAYOUT: &str = "cassie-midge-layout-v7-date-index-keys";

struct Directory(String);

impl Drop for Directory {
    fn drop(&mut self) {
        let removed = std::fs::remove_dir_all(&self.0);
        assert!(
            removed.is_ok() || std::thread::panicking(),
            "unable to remove {}",
            self.0
        );
    }
}

/// A local server that holds one row in the old form and was started again, as
/// after an upgrade.
struct Upgraded {
    // Fields drop in this order: the directory goes last.
    session: CassieSession,
    cassie: Cassie,
    _directory: Directory,
}

fn open(path: &str) -> Cassie {
    let cassie = crate::support_sql::new_local_cassie(path).expect("open local storage");
    cassie.startup().expect("startup");
    cassie
}

impl Upgraded {
    /// Stores `[element]` as an earlier version did: the text of `ARRAY['...']`
    /// without converting it.
    fn with_old_row(label: &str, table: &str, element: &str) -> Self {
        let directory = Directory(crate::support_sql::data_dir(label));
        {
            let cassie = open(&directory.0);
            let session = cassie.create_session("tester", None);
            cassie
                .execute_sql(&session, table, vec![])
                .expect("create the table");
            let old_row = serde_json::json!({
                "id": 1,
                "a": {"$cassie_array_v1": {
                    "version": 1,
                    "dimensions": [{"length": 1, "lower_bound": 1}],
                    "elements": [{"String": element}],
                }},
            });
            cassie
                .midge
                .put_document("t", Some("old".to_owned()), old_row)
                .expect("store the old row");
            drop(session);
            cassie.shutdown();
        }
        let cassie = open(&directory.0);
        let session = cassie.create_session("tester", None);
        Self {
            session,
            cassie,
            _directory: directory,
        }
    }

    /// The command of `sql`, or the state of its error.
    fn run(&self, sql: &str) -> Result<String, String> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .map(|result| result.command().to_owned())
            .map_err(|error| error.sql_state().to_owned())
    }

    fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }
}

/// Refs #2293.
#[test]
fn should_refuse_a_time_that_a_unique_array_already_holds_as_text() {
    // Arrange
    let time = "2020-01-03 10:00:00+02";
    let upgraded = Upgraded::with_old_row(
        "old-array-values",
        "CREATE TABLE t (id INT, a TIMESTAMPTZ[] UNIQUE)",
        time,
    );

    // Act
    let inserted = upgraded.run(&format!(
        "INSERT INTO t VALUES (2, ARRAY['{time}']::TIMESTAMPTZ[])"
    ));
    let different_bounds = upgraded.run(&format!(
        "INSERT INTO t VALUES (3, '[0:0]={{\"{time}\"}}'::TIMESTAMPTZ[])"
    ));
    let other_zone =
        upgraded.run("INSERT INTO t VALUES (4, ARRAY['2020-01-03 08:00:00+00']::TIMESTAMPTZ[])");

    // Assert
    assert!(different_bounds.is_ok(), "{different_bounds:?}");
    assert_eq!(other_zone, Err("23505".to_owned()));
    let same = format!("SELECT count(*) FROM t WHERE a = ARRAY['{time}']::TIMESTAMPTZ[]");
    assert_eq!(
        (inserted, upgraded.rows(&same)),
        (Err("23505".to_owned()), vec![vec![Value::Int64(1)]]),
        "(INSERT, rows with the same time)"
    );
}

/// Refs #2293.
#[test]
fn should_refuse_a_time_with_zone_that_a_unique_array_already_holds_as_text() {
    // Arrange
    let upgraded = Upgraded::with_old_row(
        "old-array-values-timetz",
        "CREATE TABLE t (id INT, a TIMETZ[] UNIQUE)",
        "10:00+02",
    );

    // Act
    let inserted = upgraded.run("INSERT INTO t VALUES (2, ARRAY['10:00+02']::TIMETZ[])");

    // Assert
    assert_eq!(inserted, Err("23505".to_owned()));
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
            .execute_sql(&session, "CREATE TABLE t (id INT, a TIMESTAMPTZ[])", vec![])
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
    {
        // Counts the rows, which the seeded document did not.
        let cassie = Cassie::new_local_with_data_dir_and_config(directory.path(), config.clone())
            .expect("reopen local fixture");
        cassie.startup().expect("startup that counts the rows");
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
    assert_eq!(
        row_reads, 0,
        "startup must skip rows without the unique array index"
    );
    assert!(restarted
        .midge
        .get_document("t", "old")
        .expect("read the seeded document")
        .is_some());
    restarted.shutdown();
}
