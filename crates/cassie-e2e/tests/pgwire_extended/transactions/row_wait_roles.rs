//! A role without administrative rights finishes its write after it waited for
//! another transaction, as an administrator does.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture};
use std::time::{Duration, Instant};

const ROLE: &str = "row_writer";
const REPEATABLE_READ: [&str; 2] = [
    "BEGIN ISOLATION LEVEL REPEATABLE READ",
    "SELECT count(*) FROM held",
];
const REVOKE: &str = "REVOKE UPDATE, DELETE ON TABLE held FROM row_writer";

/// Writes that need row 1 of `held`, with the value it holds afterwards when
/// the owner rolls back (`v` was 1) and when it commits (`v` is 100). `None`
/// stands for a deleted row.
const WRITES: [(&str, Option<&str>, Option<&str>); 5] = [
    (
        "UPDATE held SET v = v + 10 WHERE id = 1",
        Some("11"),
        Some("110"),
    ),
    ("DELETE FROM public.held WHERE id = 1", None, None),
    (
        "INSERT INTO held VALUES (1, 50) \
         ON CONFLICT (id) DO UPDATE SET v = held.v + excluded.v",
        Some("51"),
        Some("150"),
    ),
    (
        "MERGE INTO held USING source ON held.id = source.id \
         WHEN MATCHED THEN UPDATE SET v = held.v + source.v",
        Some("10"),
        Some("109"),
    ),
    (
        "UPDATE held SET v = held.v + s.v FROM source s WHERE s.id = held.id RETURNING held.*",
        Some("10"),
        Some("109"),
    ),
];

struct Contended {
    fixture: WireFixture,
}

impl Contended {
    async fn new(fixture: WireFixture) -> Self {
        let mut admin = fixture.connect().await;
        let role = format!(
            "CREATE ROLE {ROLE} LOGIN PASSWORD '{}'",
            test_root_password()
        );
        for sql in [
            role.as_str(),
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE source (id INT PRIMARY KEY, v INT)",
            "INSERT INTO source VALUES (1, 9)",
            "CREATE SCHEMA app",
            "CREATE TABLE app.\"HeldRows\" (id INT PRIMARY KEY, v INT)",
            "INSERT INTO app.\"HeldRows\" VALUES (1, 1)",
            "GRANT CONNECT ON DATABASE postgres TO row_writer",
            "GRANT USAGE ON SCHEMA public TO row_writer",
            "GRANT USAGE ON SCHEMA app TO row_writer",
            "GRANT SELECT ON TABLE source TO row_writer",
            "GRANT SELECT, UPDATE ON TABLE app.\"HeldRows\" TO row_writer",
        ] {
            admin.rows(sql).await;
        }
        Self { fixture }
    }

    /// Runs `write` as the role, after `before`, while an owner holds row 1 of
    /// `table`. Then runs `meanwhile` and ends the owner with `end`. Returns
    /// the error of the role's transaction and the stored values.
    async fn outcome(
        &self,
        table: &str,
        (before, write): (&[&str], &str),
        meanwhile: &[&str],
        end: &str,
    ) -> (Option<String>, Rows) {
        let hold = format!("UPDATE {table} SET v = 100 WHERE id = 1");
        self.outcome_beside(&hold, table, (before, write), meanwhile, end)
            .await
    }

    /// Like `outcome`, with an owner that ran `hold`.
    async fn outcome_beside(
        &self,
        hold: &str,
        table: &str,
        (before, write): (&[&str], &str),
        meanwhile: &[&str],
        end: &str,
    ) -> (Option<String>, Rows) {
        let mut admin = self.fixture.connect().await;
        admin.rows(&format!("DELETE FROM {table}")).await;
        admin
            .rows(&format!("INSERT INTO {table} VALUES (1, 1)"))
            .await;
        admin
            .rows("GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE held TO row_writer")
            .await;
        let mut owner = self.fixture.connect().await;
        owner.rows("BEGIN").await;
        owner.rows(hold).await;
        let mut writer = self.fixture.connect_as(ROLE, test_root_password()).await;
        for sql in before {
            writer.rows(sql).await;
        }
        let (frames, ()) = tokio::join!(writer.frames(write), async {
            self.wait_for_the_writer(write).await;
            for sql in meanwhile {
                admin.rows(sql).await;
            }
            owner.rows(end).await;
        });
        let mut error = wire::error_code(&frames);
        if !before.is_empty() {
            let ended = writer.frames("COMMIT").await;
            error = error.or(wire::error_code(&ended));
        }
        (
            error,
            admin
                .rows(&format!("SELECT v FROM {table} ORDER BY id"))
                .await,
        )
    }

    async fn wait_for_the_writer(&self, write: &str) {
        let started = Instant::now();
        while self.fixture.cassie.metrics()["transactions"]["unique_waiters"].as_u64() != Some(1) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "must wait: {write}"
            );
            tokio::task::yield_now().await;
        }
    }
}

fn stored(value: Option<&str>) -> Rows {
    value
        .into_iter()
        .map(|value| vec![Some(value.to_owned())])
        .collect()
}

#[test]
fn should_finish_the_write_of_a_role_after_its_wait() {
    // Arrange
    let mut expected = Vec::new();
    for (write, rolled_back, committed) in WRITES {
        expected.push((write, "ROLLBACK", (None, stored(rolled_back))));
        expected.push((write, "COMMIT", (None, stored(committed))));
    }

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for (write, ..) in WRITES {
            for end in ["ROLLBACK", "COMMIT"] {
                let outcome = contended.outcome("held", (&[], write), &[], end).await;
                outcomes.push((write, end, outcome));
            }
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_report_a_conflict_to_a_role_under_repeatable_read() {
    // Arrange
    let conflict = Some("40001".to_owned());
    let mut expected = Vec::new();
    for (write, rolled_back, _) in WRITES {
        expected.push((write, "ROLLBACK", (None, stored(rolled_back))));
        expected.push((write, "COMMIT", (conflict.clone(), stored(Some("100")))));
    }

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for (write, ..) in WRITES {
            for end in ["ROLLBACK", "COMMIT"] {
                let outcome = contended
                    .outcome("held", (&REPEATABLE_READ, write), &[], end)
                    .await;
                outcomes.push((write, end, outcome));
            }
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_finish_the_insert_of_a_role_after_its_wait() {
    // Arrange
    let hold = "INSERT INTO held VALUES (7, 1)";
    let inserts = [
        "INSERT INTO held VALUES (7, 70)",
        "INSERT INTO held (id, v) SELECT 7, max(v) + 61 FROM source RETURNING id",
    ];
    let duplicate = Some("23505".to_owned());
    let expected = inserts.map(|insert| {
        [
            (
                insert,
                (None, [stored(Some("1")), stored(Some("70"))].concat()),
            ),
            (
                insert,
                (
                    duplicate.clone(),
                    [stored(Some("1")), stored(Some("1"))].concat(),
                ),
            ),
        ]
    });

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for insert in inserts {
            for end in ["ROLLBACK", "COMMIT"] {
                let outcome = contended
                    .outcome_beside(hold, "held", (&[], insert), &[], end)
                    .await;
                outcomes.push((insert, outcome));
            }
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected.concat());
}

#[test]
fn should_find_a_quoted_table_of_another_schema_after_the_wait() {
    // Arrange
    let table = "app.\"HeldRows\"";
    let write = "UPDATE app.\"HeldRows\" SET v = v + 10 WHERE id = 1";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        contended.outcome(table, (&[], write), &[], "COMMIT").await
    });

    // Assert
    assert_eq!(outcome, (None, stored(Some("110"))));
}

#[test]
fn should_refuse_a_write_whose_privilege_was_revoked_during_the_wait() {
    // Arrange
    let writes = [WRITES[0].0, WRITES[1].0, WRITES[2].0, WRITES[3].0];
    let refused = (Some("42501".to_owned()), stored(Some("1")));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for write in writes {
            let outcome = contended
                .outcome("held", (&[], write), &[REVOKE], "ROLLBACK")
                .await;
            outcomes.push((write, outcome));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, writes.map(|write| (write, refused.clone())));
}
