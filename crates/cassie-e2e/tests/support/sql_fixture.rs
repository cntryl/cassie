//! Ephemeral SQL correctness fixtures, with explicit local storage for persistence tests.
#![allow(dead_code)]

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;
use std::io::Write;

pub struct SqlFixture {
    // Fields drop in declaration order; directory cleanup must come last.
    pub session: CassieSession,
    pub cassie: Cassie,
    path: Option<FixtureDirectory>,
}

struct FixtureDirectory {
    path: String,
}

impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            if std::thread::panicking() {
                // Report even without a subscriber; diagnostic I/O failure must not
                // replace the panic that is already unwinding.
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "fixture directory cleanup failed during unwind: {}: {error}",
                    self.path
                );
                tracing::warn!(
                    directory = %self.path,
                    %error,
                    "fixture directory cleanup failed during unwind"
                );
            } else {
                panic!("unable to remove fixture directory {}: {error}", self.path);
            }
        }
    }
}

/// Opens a fresh in-memory instance and runs every `setup` statement.
///
/// # Panics
///
/// Panics when the instance cannot be created or a setup statement fails.
#[must_use]
pub fn sql_fixture(label: &str, setup: &[&str]) -> SqlFixture {
    let mut config = cassie::config::CassieRuntimeConfig::from_env().expect("runtime config");
    if config.password.is_empty() {
        crate::support_sql::test_root_password().clone_into(&mut config.password);
    }
    sql_fixture_with_config(label, setup, config)
}

/// Opens a fresh instance with explicit query controls and seeds it by SQL.
///
/// # Panics
///
/// Panics when the instance cannot be created or a setup statement fails.
#[must_use]
pub fn sql_fixture_with_config(
    label: &str,
    setup: &[&str],
    config: cassie::config::CassieRuntimeConfig,
) -> SqlFixture {
    let cassie = Cassie::new_in_memory_with_config(config).expect("create ephemeral Cassie");
    seeded_fixture(cassie, None, setup, label)
}

/// Opens a local fixture for tests of persistence, restart, or directory cleanup.
///
/// # Panics
///
/// Panics when construction or a setup statement fails.
#[must_use]
pub fn local_sql_fixture_with_config(
    label: &str,
    setup: &[&str],
    config: cassie::config::CassieRuntimeConfig,
) -> SqlFixture {
    crate::support_sql::use_local_storage();
    let path = crate::support_sql::data_dir(label);
    let directory = FixtureDirectory { path: path.clone() };
    let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("create Cassie");
    seeded_fixture(cassie, Some(directory), setup, label)
}

fn seeded_fixture(
    cassie: Cassie,
    path: Option<FixtureDirectory>,
    setup: &[&str],
    label: &str,
) -> SqlFixture {
    let installs_vector = setup
        .iter()
        .any(|sql| sql.to_ascii_lowercase().contains("extension vector"));
    if !installs_vector
        && setup
            .iter()
            .any(|sql| sql.to_ascii_lowercase().contains("vector"))
    {
        crate::support_sql::install_vector_extension(&cassie);
    }
    let session = cassie.create_session("tester", None);
    let root = cassie.create_session("root", None);
    for sql in setup {
        // Only root may manage installed extensions.
        let owner = if sql.trim_start().to_ascii_lowercase().contains("extension ") {
            &root
        } else {
            &session
        };
        assert!(
            cassie.execute_sql(owner, sql, vec![]).is_ok(),
            "setup statement failed in {label}: {sql}"
        );
    }
    SqlFixture {
        session,
        cassie,
        path,
    }
}

impl SqlFixture {
    /// Runs `sql` and returns the full result.
    ///
    /// # Errors
    ///
    /// Returns the engine error for a failing statement.
    pub fn execute(&self, sql: &str) -> Result<QueryResult, CassieError> {
        self.cassie.execute_sql(&self.session, sql, vec![])
    }

    /// Runs `sql` as `root`, the only role that may manage installed extensions.
    ///
    /// # Errors
    ///
    /// Returns the engine error for a failing statement.
    pub fn execute_as_root(&self, sql: &str) -> Result<QueryResult, CassieError> {
        let root = self.cassie.create_session("root", None);
        self.cassie.execute_sql(&root, sql, vec![])
    }

    /// Runs `sql` and returns its rows.
    ///
    /// # Panics
    ///
    /// Panics when the statement fails.
    #[must_use]
    pub fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        let result = match self.execute(sql) {
            Ok(result) => result,
            Err(error) => panic!("query failed: {sql}: {error}"),
        };
        result.rows().to_vec()
    }

    /// Runs `sql`, which must fail, and returns the error.
    ///
    /// # Panics
    ///
    /// Panics when the statement succeeds.
    #[must_use]
    pub fn error(&self, sql: &str) -> CassieError {
        match self.execute(sql) {
            Ok(_) => panic!("query should fail: {sql}"),
            Err(error) => error,
        }
    }
}

impl Drop for SqlFixture {
    fn drop(&mut self) {
        // Retain the prohibition on moving public owners out of this fixture.
        // The session, Cassie and directory guard then drop in declaration order.
    }
}

#[cfg(test)]
#[path = "teardown_evidence.rs"]
mod teardown_evidence;

#[cfg(test)]
mod teardown_tests {
    use super::*;

    #[test]
    fn should_drop_sql_fixture_owners_before_removing_directory() {
        // Arrange
        crate::support_sql::use_local_storage();
        for startup in [false, true] {
            let fixture = local_sql_fixture_with_config(
                "782-generic-drop-order",
                &[],
                cassie::config::CassieRuntimeConfig::from_env().expect("runtime config"),
            );
            if startup {
                fixture.cassie.startup().expect("startup control");
            }
            let path = fixture
                .path
                .as_ref()
                .expect("local fixture directory")
                .path
                .clone();
            let result = fixture
                .execute("SELECT CAST(7 AS BIGINT) AS n UNION ALL SELECT CAST(8 AS BIGINT) AS n")
                .expect("same generic SQL");
            assert_eq!(
                result.rows(),
                vec![vec![Value::Int64(7)], vec![Value::Int64(8)]]
            );
            drop(result);

            // Act
            let captured = teardown_evidence::capture_warnings(|| drop(fixture));

            // Assert
            assert!(
                !std::path::Path::new(&path).exists(),
                "strict cleanup removed owned path"
            );
            assert!(
                !captured.contains("Midge graceful shutdown did not complete"),
                "owners must close before directory cleanup: {captured}"
            );
        }
    }

    #[test]
    fn should_report_directory_cleanup_failure_on_normal_drop() {
        // Arrange
        let directory = FixtureDirectory {
            path: std::env::temp_dir()
                .join(format!("cassie-missing-fixture-{}", uuid::Uuid::new_v4()))
                .to_string_lossy()
                .into_owned(),
        };

        // Act
        let result = std::panic::catch_unwind(|| drop(directory));

        // Assert
        assert!(
            result.is_err(),
            "normal cleanup failure must remain visible"
        );
    }

    #[test]
    fn should_report_cleanup_error_without_replacing_an_existing_panic() {
        // Arrange
        let path = std::env::temp_dir()
            .join(format!("cassie-missing-fixture-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned();
        let mut caught = None;

        // Act
        let captured = teardown_evidence::capture_warnings(|| {
            caught = Some(std::panic::catch_unwind(|| {
                let _directory = FixtureDirectory { path };
                panic!("original fixture failure");
            }));
        });

        // Assert
        let error = caught
            .expect("unwind observed")
            .expect_err("original panic");
        assert_eq!(
            error.downcast_ref::<&str>(),
            Some(&"original fixture failure")
        );
        assert!(captured.contains("fixture directory cleanup failed during unwind"));
    }

    #[test]
    fn should_report_cleanup_error_during_unwind_without_a_subscriber() {
        // Arrange
        const CHILD_PROBE: &str = "CASSIE_TEST_FIXTURE_CLEANUP_REPORT_CHILD";
        if std::env::var_os(CHILD_PROBE).is_some() {
            let path = std::env::temp_dir()
                .join(format!("cassie-missing-fixture-{}", uuid::Uuid::new_v4()))
                .to_string_lossy()
                .into_owned();

            // Execute the isolated child's unwind probe.
            let result = std::panic::catch_unwind(|| {
                let _directory = FixtureDirectory { path };
                panic!("original fixture failure");
            });

            // Preserve the original panic for the parent protocol.
            assert_eq!(
                result.expect_err("original panic").downcast_ref::<&str>(),
                Some(&"original fixture failure")
            );
            return;
        }
        let executable = std::env::current_exe().expect("test executable");

        // Act
        let result = std::process::Command::new(executable)
            .arg("support_sql_fixture::teardown_tests::should_report_cleanup_error_during_unwind_without_a_subscriber")
            .arg("--exact")
            .arg("--nocapture")
            .env(CHILD_PROBE, "1")
            .output()
            .expect("isolated unwind probe");

        // Assert
        assert!(result.status.success(), "original unwind remains catchable");
        let stderr = String::from_utf8(result.stderr).expect("UTF8 diagnostics");
        assert!(
            stderr.contains("fixture directory cleanup failed during unwind"),
            "cleanup failure must remain visible without logging configuration: {stderr}"
        );
    }
}
