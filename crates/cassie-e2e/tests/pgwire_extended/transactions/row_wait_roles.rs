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
const WRITES: [(&str, Option<&str>, Option<&str>); 6] = [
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
    (
        "INSERT INTO held VALUES (1, 50) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT held.v + source.v FROM source WHERE source.id = held.id)",
        Some("10"),
        Some("109"),
    ),
];

/// Like `WRITES`, under a `WITH` name (#2122). Each reads `source`.
const WITH_WRITES: [(&str, Option<&str>, Option<&str>); 6] = [
    (
        "WITH s AS (SELECT id, v FROM source) \
         UPDATE held SET v = held.v + s.v FROM s WHERE s.id = held.id",
        Some("10"),
        Some("109"),
    ),
    (
        "WITH s AS (SELECT v FROM source) \
         UPDATE held SET v = held.v + (SELECT max(v) FROM s) WHERE id = 1",
        Some("10"),
        Some("109"),
    ),
    (
        "WITH s AS (SELECT id FROM source) DELETE FROM held USING s WHERE held.id = s.id",
        None,
        None,
    ),
    (
        "WITH s AS (SELECT id, v FROM source) MERGE INTO held USING s ON held.id = s.id \
         WHEN MATCHED THEN UPDATE SET v = held.v + s.v",
        Some("10"),
        Some("109"),
    ),
    (
        "WITH s AS (SELECT id, v FROM source) INSERT INTO held SELECT id, v FROM s \
         ON CONFLICT (id) DO UPDATE SET v = held.v + excluded.v",
        Some("10"),
        Some("109"),
    ),
    (
        "WITH s AS (SELECT v FROM source) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = held.v + (SELECT max(v) FROM s)",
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
        admin.create_login_role(ROLE).await;
        for sql in [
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

    async fn admin(&self, statements: &[&str]) {
        let mut admin = self.fixture.connect().await;
        for sql in statements {
            admin.rows(sql).await;
        }
    }

    /// Adds the graph `social` over `people`, which the role may read.
    async fn add_a_graph(&self) {
        self.admin(&[
            "CREATE TABLE people (id BIGINT PRIMARY KEY, name TEXT)",
            "CREATE TABLE knows (id BIGINT PRIMARY KEY, a BIGINT, b BIGINT)",
            "INSERT INTO people VALUES (41, 'x'), (42, 'y')",
            "INSERT INTO knows VALUES (1, 41, 42)",
            "CREATE PROPERTY GRAPH social \
             VERTEX TABLES (people AS person KEY (id) LABEL person PROPERTIES (id, name)) \
             EDGE TABLES (knows AS kn KEY (id) \
             SOURCE KEY (a) REFERENCES person (id) \
             DESTINATION KEY (b) REFERENCES person (id) \
             LABEL knows PROPERTIES (id))",
            "GRANT SELECT ON TABLE people TO row_writer",
        ])
        .await;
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

#[test]
fn should_refuse_a_write_whose_graph_became_unreadable_during_the_wait() {
    // Arrange
    let revoke = "REVOKE SELECT ON TABLE people FROM row_writer";
    let writes = [
        "UPDATE held SET v = 9 FROM GRAPH_TABLE (social MATCH (p IS person) \
         COLUMNS (p.id AS id)) AS g WHERE g.id = 41 AND held.id = 1",
        "DELETE FROM held USING GRAPH_TABLE (social MATCH (p IS person) \
         COLUMNS (p.id AS id)) AS g WHERE g.id = 41 AND held.id = 1",
    ];
    let refused = (Some("42501".to_owned()), stored(Some("1")));
    let expected = writes.map(|write| (write, None, refused.clone()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        contended.add_a_graph().await;
        let mut outcomes = Vec::new();
        for write in writes {
            let grant = ["GRANT SELECT ON TABLE people TO row_writer"];
            let (readable, _) = contended
                .outcome("held", (&[], write), &grant, "ROLLBACK")
                .await;
            let unreadable = contended
                .outcome("held", (&[], write), &[revoke], "ROLLBACK")
                .await;
            contended.admin(&grant).await;
            outcomes.push((write, readable, unreadable));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_finish_the_write_of_a_role_that_may_not_read_the_target() {
    // Arrange
    let write_only = ["REVOKE SELECT ON TABLE held FROM row_writer"];
    let writes = [
        "UPDATE held SET v = s.v FROM source s WHERE s.id = 1",
        "UPDATE held SET v = source.v FROM source",
        "MERGE INTO held USING source ON source.id = 1 \
         WHEN MATCHED THEN UPDATE SET v = source.v",
    ];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for write in writes {
            let outcome = contended
                .outcome("held", (&[], write), &write_only, "ROLLBACK")
                .await;
            outcomes.push((write, outcome));
        }
        outcomes
    });

    // Assert
    assert_eq!(
        outcomes,
        writes.map(|write| (write, (None, stored(Some("9")))))
    );
}

#[test]
fn should_check_the_tables_of_a_called_function_after_the_wait() {
    // Arrange
    let write = "UPDATE held SET v = s.top \
                 FROM (SELECT top_source() AS top) s WHERE held.id = 1";
    let revoke = ["REVOKE SELECT ON TABLE source FROM row_writer"];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        contended
            .admin(&["CREATE FUNCTION top_source() RETURNS INT AS '(SELECT max(v) FROM source)'"])
            .await;
        let readable = contended
            .outcome("held", (&[], write), &[], "ROLLBACK")
            .await;
        let unreadable = contended
            .outcome("held", (&[], write), &revoke, "ROLLBACK")
            .await;
        (readable, unreadable)
    });

    // Assert
    assert_eq!(
        outcomes,
        (
            (None, stored(Some("9"))),
            (Some("42501".to_owned()), stored(Some("1")))
        )
    );
}

#[test]
fn should_finish_the_with_write_of_a_role_after_its_wait() {
    // Arrange
    let data_modifying =
        "WITH b AS (UPDATE held SET v = v + 10 WHERE id = 1 RETURNING v) SELECT v FROM b";
    let writes = [
        &WITH_WRITES[..],
        &[(data_modifying, Some("11"), Some("110"))],
    ]
    .concat();
    let mut expected = Vec::new();
    for (write, rolled_back, committed) in writes.clone() {
        expected.push((write, "ROLLBACK", (None, stored(rolled_back))));
        expected.push((write, "COMMIT", (None, stored(committed))));
    }

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for (write, ..) in writes {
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
fn should_refuse_a_with_write_whose_source_was_revoked_during_the_wait() {
    // Arrange
    let revoke = ["REVOKE SELECT ON TABLE source FROM row_writer"];
    let writes = WITH_WRITES.map(|(write, ..)| write);
    let refused = (Some("42501".to_owned()), stored(Some("1")));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        let mut outcomes = Vec::new();
        for write in writes {
            let outcome = contended
                .outcome("held", (&[], write), &revoke, "ROLLBACK")
                .await;
            contended
                .admin(&["GRANT SELECT ON TABLE source TO row_writer"])
                .await;
            outcomes.push((write, outcome));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, writes.map(|write| (write, refused.clone())));
}

#[test]
fn should_check_the_tables_of_a_function_a_write_calls() {
    // Arrange
    let writes = [
        "UPDATE held SET v = top_source() WHERE id = 1",
        "UPDATE held SET v = 0 WHERE id = 1 AND v < top_source()",
        "DELETE FROM held WHERE id = 1 AND v < top_source()",
        "INSERT INTO held VALUES (1, 50) ON CONFLICT (id) DO UPDATE SET v = top_source()",
        "UPDATE held SET v = 2 WHERE id = 1 RETURNING top_source()",
        "INSERT INTO held VALUES (2, top_source())",
    ];
    let revoke = ["REVOKE SELECT ON TABLE source FROM row_writer"];
    let grant = ["GRANT SELECT ON TABLE source TO row_writer"];
    let refused = (Some("42501".to_owned()), stored(Some("1")));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        contended
            .admin(&["CREATE FUNCTION top_source() RETURNS INT AS '(SELECT max(v) FROM source)'"])
            .await;
        let mut outcomes = Vec::new();
        for write in writes {
            // A write that waits for no row is refused when it starts.
            let during = if write.starts_with("INSERT INTO held VALUES (2") {
                None
            } else {
                Some(
                    contended
                        .outcome("held", (&[], write), &revoke, "ROLLBACK")
                        .await,
                )
            };
            contended.admin(&revoke).await;
            let mut idle = contended
                .fixture
                .connect_as(ROLE, test_root_password())
                .await;
            let before = wire::error_code(&idle.frames(write).await);
            contended.admin(&grant).await;
            outcomes.push((write, during, before));
        }
        outcomes
    });

    // Assert
    let expected = writes.map(|write| {
        let during = (!write.starts_with("INSERT INTO held VALUES (2")).then(|| refused.clone());
        (write, during, Some("42501".to_owned()))
    });
    assert_eq!(outcomes, expected);
}

#[test]
fn should_run_each_with_query_once_across_a_row_wait() {
    // Arrange
    // Each write, with the value of row 1 after the owner rolls back and after
    // it commits, and the rows that the `WITH` queries leave in `log`.
    type RunOnce = (&'static str, [(&'static str, &'static [&'static str]); 2]);
    let writes: [RunOnce; 3] = [
        (
            "WITH a AS (INSERT INTO log VALUES (7) RETURNING id), \
             b AS (INSERT INTO log SELECT id + 1 FROM a RETURNING id) \
             UPDATE held SET v = held.v + (SELECT max(id) FROM b) WHERE id = 1",
            [("9", &["7", "8"]), ("108", &["7", "8"])],
        ),
        (
            "WITH a AS (UPDATE held SET v = v + 10 WHERE id = 1 RETURNING v), \
             b AS (INSERT INTO log SELECT v FROM a RETURNING id) SELECT * FROM b",
            [("11", &["11"]), ("110", &["110"])],
        ),
        (
            "WITH s AS (SELECT random() AS n) UPDATE held SET v = held.v + \
             (CASE WHEN (SELECT n FROM s) = (SELECT n FROM s) THEN 1000 ELSE 0 END) WHERE id = 1",
            [("1001", &[]), ("1100", &[])],
        ),
    ];
    let expected: Vec<_> = writes
        .iter()
        .flat_map(|(write, ends)| {
            ["ROLLBACK", "COMMIT"]
                .into_iter()
                .zip(ends)
                .map(|(end, (value, log))| {
                    let log: Rows = log.iter().map(|id| vec![Some((*id).to_owned())]).collect();
                    (*write, end, (None, stored(Some(*value))), log)
                })
        })
        .collect();

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let contended = Contended::new(fixture).await;
        contended
            .admin(&[
                "CREATE TABLE log (id INT)",
                "GRANT SELECT, INSERT ON TABLE log TO row_writer",
            ])
            .await;
        let mut outcomes = Vec::new();
        for (write, _) in writes {
            for end in ["ROLLBACK", "COMMIT"] {
                contended.admin(&["DELETE FROM log"]).await;
                let outcome = contended.outcome("held", (&[], write), &[], end).await;
                let mut admin = contended.fixture.connect().await;
                let log = admin.rows("SELECT id FROM log ORDER BY id").await;
                outcomes.push((write, end, outcome, log));
            }
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}
