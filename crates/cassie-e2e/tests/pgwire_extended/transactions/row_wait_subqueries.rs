//! The subqueries of a write that waited for a row read the data as the
//! statement began, and the row itself is read as its owner left it.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{text_rows, with_wire_fixture, Rows, WireFixture};
use std::time::{Duration, Instant};

const SETUP: [&str; 2] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE note (id INT PRIMARY KEY, w INT, hid INT)",
];
const RESET: [&str; 4] = [
    "DELETE FROM held",
    "DELETE FROM note",
    "INSERT INTO held VALUES (1, 10), (2, 20)",
    "INSERT INTO note VALUES (1, 30, 1), (2, 40, 2)",
];
const OWNER: [&str; 3] = [
    "BEGIN",
    "UPDATE held SET v = 100 WHERE id = 1",
    "INSERT INTO note VALUES (7, 500, 1)",
];
const ENDS: [&str; 2] = ["ROLLBACK", "COMMIT"];

struct Waiting {
    /// Statements that open the transaction of the write, if it has one.
    before: &'static [&'static str],
    write: &'static str,
    /// Its rows, and `v` of `held` afterwards, when the owner rolls back and
    /// when it commits.
    ends: [(&'static str, &'static str); 2],
}

const UPSERTS: [Waiting; 6] = [
    Waiting {
        before: &[],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE \
                SET v = held.v + (SELECT max(w) FROM note WHERE hid = held.id)",
        ends: [("", "40 20"), ("", "130 20")],
    },
    Waiting {
        before: &[],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = held.v + 1 \
                WHERE (SELECT max(w) FROM note) < 100 RETURNING v",
        ends: [("11", "11 20"), ("101", "101 20")],
    },
    Waiting {
        before: &[],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE \
                SET (v) = (SELECT max(w) + held.v FROM note WHERE hid = held.id) RETURNING v",
        ends: [("40", "40 20"), ("130", "130 20")],
    },
    Waiting {
        before: &[],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE \
                SET v = held.v + (SELECT v FROM held WHERE id = 1) RETURNING v",
        ends: [("20", "20 20"), ("110", "110 20")],
    },
    Waiting {
        before: &[],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = held.v + 1 \
                RETURNING v, (SELECT max(w) FROM note), (SELECT sum(v) FROM held)",
        ends: [("11:40:30", "11 20"), ("101:40:30", "101 20")],
    },
    Waiting {
        before: &[
            "BEGIN",
            "INSERT INTO note VALUES (9, 7, 1)",
            "UPDATE held SET v = 25 WHERE id = 2",
        ],
        write: "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE \
                SET v = held.v + (SELECT max(w) FROM note WHERE hid = held.id) \
                RETURNING v, (SELECT sum(v) FROM held), (SELECT count(*) FROM note)",
        ends: [("40:35:3", "40 25"), ("130:35:3", "130 25")],
    },
];

/// The other writes, which read the same view.
const OTHERS: [Waiting; 3] = [
    Waiting {
        before: &[],
        write: "UPDATE held SET v = held.v + (SELECT max(w) FROM note WHERE hid = held.id) \
                WHERE id = 1 RETURNING v, (SELECT sum(v) FROM held)",
        ends: [("40:30", "40 20"), ("130:30", "130 20")],
    },
    Waiting {
        before: &[],
        write: "DELETE FROM held WHERE id = 1 \
                RETURNING (SELECT max(w) FROM note), (SELECT sum(v) FROM held)",
        ends: [("40:30", "20"), ("40:30", "20")],
    },
    Waiting {
        before: &[],
        write: "MERGE INTO held USING (VALUES (1)) AS s(k) ON held.id = s.k WHEN MATCHED \
                THEN UPDATE SET v = held.v + (SELECT max(w) FROM note WHERE hid = held.id) \
                RETURNING held.v, (SELECT sum(v) FROM held)",
        ends: [("40:30", "40 20"), ("130:30", "130 20")],
    },
];

fn rows(text: &str) -> Rows {
    if text.is_empty() {
        Vec::new()
    } else {
        text_rows(text)
    }
}

async fn wait_for_the_writer(fixture: &WireFixture, write: &str) {
    let started = Instant::now();
    while fixture.cassie.metrics()["transactions"]["unique_waiters"].as_u64() != Some(1) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "must wait: {write}"
        );
        tokio::task::yield_now().await;
    }
}

/// The rows of `case` and of `held` once the owner, for which it waited, ran
/// `end`.
async fn after_a_wait(fixture: &WireFixture, case: &Waiting, end: &str) -> (Rows, Rows) {
    let mut admin = fixture.connect().await;
    for sql in RESET {
        admin.rows(sql).await;
    }
    let mut owner = fixture.connect().await;
    for sql in OWNER {
        owner.rows(sql).await;
    }
    let mut writer = fixture.connect().await;
    for sql in case.before {
        writer.rows(sql).await;
    }
    let (frames, ()) = tokio::join!(writer.frames(case.write), async {
        wait_for_the_writer(fixture, case.write).await;
        owner.rows(end).await;
    });
    assert_eq!(wire::error_code(&frames), None, "{}", case.write);
    if !case.before.is_empty() {
        writer.rows("COMMIT").await;
    }
    (
        wire::data_rows(&frames),
        admin.rows("SELECT v FROM held ORDER BY id").await,
    )
}

/// Each write and how its owner ended, its rows, and `held` afterwards.
type Outcomes = Vec<(String, Rows, Rows)>;

/// What each write of `cases` returned and left, beside what it should.
fn check(cases: &'static [Waiting]) -> (Outcomes, Outcomes) {
    let expected = cases
        .iter()
        .flat_map(|case| {
            ENDS.into_iter()
                .zip(case.ends)
                .map(|(end, (returned, held))| {
                    (format!("{end}: {}", case.write), rows(returned), rows(held))
                })
        })
        .collect();
    let actual = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in SETUP {
            admin.rows(sql).await;
        }
        let mut actual = Vec::new();
        for case in cases {
            for end in ENDS {
                let (returned, held) = after_a_wait(&fixture, case, end).await;
                actual.push((format!("{end}: {}", case.write), returned, held));
            }
        }
        actual
    });
    (actual, expected)
}

#[test]
fn should_read_the_data_of_the_statement_start_in_an_upsert_that_waited() {
    // Arrange
    let cases = &UPSERTS;

    // Act
    let (actual, expected) = check(cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_the_data_of_the_statement_start_in_another_write_that_waited() {
    // Arrange
    let cases = &OTHERS;

    // Act
    let (actual, expected) = check(cases);

    // Assert
    assert_eq!(actual, expected);
}
