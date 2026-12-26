//! A write that waited while an administrator took a right away.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_waiting_sessions::reaches;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture};

const ROLE: &str = "function_caller";
/// Each needs row 1 of `t` and reads `src` through `f2`.
const WRITES: [&str; 3] = [
    "UPDATE t SET v = s.m FROM (SELECT f2() AS m) s WHERE t.id = 1",
    "MERGE INTO t USING (SELECT f2() AS m) s ON t.id = 1 WHEN MATCHED THEN UPDATE SET v = s.m",
    "DELETE FROM t USING (SELECT f2() AS m) s WHERE t.id = 1 AND s.m = 9",
];
const CONTROL_WRITES: [&str; 2] = [
    "UPDATE t SET v = s.m FROM (SELECT max(v) AS m FROM src) s WHERE t.id = 1",
    "UPDATE t SET v = s.m FROM (SELECT f2() AS m) s WHERE t.id = 1",
];

async fn prepare(fixture: &WireFixture) {
    let mut admin = fixture.connect().await;
    admin.create_login_role(ROLE).await;
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE src (v INT)",
        "INSERT INTO src VALUES (9)",
        "GRANT CONNECT ON DATABASE postgres TO function_caller",
        "GRANT USAGE ON SCHEMA public TO function_caller",
        "GRANT SELECT, UPDATE, DELETE ON TABLE t TO function_caller",
    ] {
        admin.rows(sql).await;
    }
}

/// Runs `write` as the role while an owner holds row 1 of `t`. Runs
/// `meanwhile` during the wait and rolls the owner back. Returns whether the
/// write was refused, and the stored values.
async fn outcome(fixture: &WireFixture, write: &str, meanwhile: &[&str]) -> (bool, Rows) {
    let mut admin = fixture.connect().await;
    for sql in [
        "DROP FUNCTION IF EXISTS f2",
        "CREATE FUNCTION f2() RETURNS INT AS \"(SELECT max(v) FROM src)\"",
        "GRANT SELECT ON TABLE src TO function_caller",
        "DELETE FROM t",
        "INSERT INTO t VALUES (1, 1)",
    ] {
        admin.rows(sql).await;
    }
    let mut owner = fixture.connect().await;
    owner.rows("BEGIN").await;
    owner.rows("UPDATE t SET v = 100 WHERE id = 1").await;
    let mut writer = fixture.connect_as(ROLE, test_root_password()).await;
    let waits = || fixture.cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1);
    let (frames, ()) = tokio::join!(writer.frames(write), async {
        assert!(reaches(waits).await, "must wait: {write}");
        for sql in meanwhile {
            admin.rows(sql).await;
        }
        owner.rows("ROLLBACK").await;
    });
    let refused = wire::error_code(&frames).is_some();
    (refused, admin.rows("SELECT v FROM t").await)
}

/// Refs #2126.
#[test]
fn should_refuse_a_waiting_write_whose_function_was_dropped_with_its_rights() {
    // Arrange
    let meanwhile = [
        "REVOKE SELECT ON TABLE src FROM function_caller",
        "DROP FUNCTION f2",
    ];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for write in WRITES {
            outcomes.push((write, outcome(&fixture, write, &meanwhile).await));
        }
        outcomes
    });

    // Assert
    let unchanged: Rows = vec![vec![Some("1".to_owned())]];
    let expected = WRITES.map(|write| (write, (true, unchanged.clone())));
    assert_eq!(outcomes, expected, "(write, (refused, values of t))");
}

/// Refs #2126.
#[test]
fn should_keep_builtin_and_existing_function_results_after_a_wait() {
    // Arrange
    let expected_value: Rows = vec![vec![Some("9".to_owned())]];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for write in CONTROL_WRITES {
            outcomes.push((write, outcome(&fixture, write, &[]).await));
        }
        outcomes
    });

    // Assert
    let expected = CONTROL_WRITES.map(|write| (write, (false, expected_value.clone())));
    assert_eq!(outcomes, expected, "(write, (refused, values of t))");
}

/// Refs #2126. Control: a function that is still there keeps its result, also
/// when another function was dropped during the wait.
#[test]
fn should_store_a_waiting_write_whose_function_still_exists() {
    // Arrange
    let meanwhile = [
        "CREATE FUNCTION unrelated() RETURNS INT AS \"abs(-1)\"",
        "DROP FUNCTION unrelated",
    ];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        prepare(&fixture).await;
        let mut outcomes = Vec::new();
        for write in WRITES {
            outcomes.push((write, outcome(&fixture, write, &meanwhile).await));
        }
        outcomes
    });

    // Assert
    let stored: Rows = vec![vec![Some("9".to_owned())]];
    let expected = [
        (WRITES[0], (false, stored.clone())),
        (WRITES[1], (false, stored)),
        (WRITES[2], (false, Rows::new())),
    ];
    assert_eq!(outcomes, expected, "(write, (refused, values of t))");
}
