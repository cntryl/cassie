//! One read model answered over heap and column storage, with and without
//! indexes, through the simple and extended protocols and a suspended portal.

use crate::support_pgwire as wire;
use crate::support_sql_script::{on, sql, Database, Step};
use crate::support_waiting_sessions::{limited_cassie, Frames, WaitingSession};

const INT4: i32 = 23;
const INT8: i32 = 20;

const UNMATCHED: &str = "SELECT i.id FROM invoice i LEFT JOIN team t \
     ON i.team_id = t.id AND i.tenant = t.tenant WHERE t.id IS NULL ORDER BY i.id";
const QUARTER: &str = "SELECT SUM(cents), COUNT(*) FROM invoice \
     WHERE booked BETWEEN DATE '2025-04-01' AND DATE '2025-06-30'";
const BOUND_QUARTER: &str = "SELECT SUM(cents), COUNT(*) FROM invoice \
     WHERE booked BETWEEN $1::date AND $2::date";
const WRONG_TENANT: &str = "SELECT id FROM invoice WHERE id = $1 AND tenant = $2";
const ORDERED: &str = "SELECT id, cents FROM invoice WHERE tenant = 7 \
     ORDER BY booked DESC NULLS LAST, id DESC";

const ORDERED_ROWS: [&str; 8] = [
    "7|NULL", "9|-1", "8|0", "4|10", "2|20", "1|20", "3|-5", "5|10",
];

fn fixture_statements(storage: &str, indexed: bool) -> Vec<String> {
    let mut statements = vec![
        "CREATE TABLE team (id INTEGER PRIMARY KEY, tenant INTEGER NOT NULL, region TEXT)"
            .to_owned(),
        format!(
            "CREATE TABLE invoice (id INTEGER PRIMARY KEY, tenant INTEGER NOT NULL, \
             team_id INTEGER, cents INTEGER, paid BOOLEAN, booked DATE){storage}"
        ),
        "INSERT INTO team VALUES (1,7,'east'),(2,7,'east'),(3,9,'west'),(4,7,NULL),(5,7,'north')"
            .to_owned(),
        "INSERT INTO invoice VALUES \
         (1,7,1,20,true,DATE '2025-04-01'),(2,7,1,20,false,DATE '2025-04-01'),\
         (3,7,2,-5,NULL,DATE '2025-03-31'),(4,7,3,10,true,DATE '2025-06-30'),\
         (5,7,NULL,10,false,NULL),(6,9,3,30,true,DATE '2025-05-01'),\
         (7,7,4,NULL,true,DATE '2025-07-01'),(8,7,2,0,false,DATE '2025-06-30'),\
         (9,7,7,-1,NULL,DATE '2025-06-30'),(10,9,3,30,true,DATE '2025-05-01')"
            .to_owned(),
    ];
    if indexed {
        statements.push("CREATE INDEX invoice_tenant_booked_idx ON invoice(tenant, booked)".into());
        statements.push("CREATE INDEX invoice_team_idx ON invoice(team_id)".into());
    }
    statements
}

/// The same answers, asked in each way.
fn reads() -> Vec<Step> {
    vec![
        sql(UNMATCHED)
            .names(&["id"])
            .types(&[INT4])
            .returns(&["4", "5", "9"]),
        sql(UNMATCHED).bind(&[]).returns(&["4", "5", "9"]),
        sql(UNMATCHED).first_page(2).returns(&["4", "5"]),
        sql(QUARTER)
            .names(&["sum", "count"])
            .types(&[INT8, INT8])
            .returns(&["109|7"]),
        sql(BOUND_QUARTER)
            .bind(&["2025-04-01", "2025-06-30"])
            .returns(&["109|7"]),
        sql(WRONG_TENANT).bind(&["2", "9"]).returns_nothing(),
        sql(WRONG_TENANT)
            .declare(&[INT4, INT4])
            .bind_binary(&[&2_i32.to_be_bytes(), &7_i32.to_be_bytes()])
            .returns(&["2"]),
        sql(ORDERED).returns(&ORDERED_ROWS),
        sql(ORDERED).first_page(2).returns(&ORDERED_ROWS[..2]),
    ]
}

fn staged_writes() -> Vec<Step> {
    vec![
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE invoice SET cents = 28, team_id = 2 WHERE id = 2").completes("UPDATE 1"),
        sql("DELETE FROM invoice WHERE id = 6").completes("DELETE 1"),
        sql("INSERT INTO invoice VALUES (11,7,1,3,true,DATE '2025-04-02')").completes("INSERT 0 1"),
    ]
}

fn lifecycle() -> Vec<Step> {
    let mut script = reads();
    script.extend(staged_writes());
    script.extend([
        sql(QUARTER).returns(&["90|7"]),
        sql(BOUND_QUARTER)
            .bind(&["2025-04-01", "2025-06-30"])
            .returns(&["90|7"]),
        sql(UNMATCHED).returns(&["4", "5", "9"]),
        on("b", QUARTER).returns(&["109|7"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql(QUARTER).returns(&["109|7"]),
    ]);
    script.extend(staged_writes());
    script.extend([
        sql("COMMIT").completes("COMMIT"),
        sql(QUARTER).returns(&["90|7"]),
        on("b", QUARTER).returns(&["90|7"]),
        sql(UNMATCHED).returns(&["4", "5", "9"]),
        sql(WRONG_TENANT).bind(&["2", "9"]).returns_nothing(),
    ]);
    script
}

/// Refs #1866.
#[test]
fn should_answer_the_read_model_alike_over_storage_as_well_as_index_choices() {
    // Arrange
    let variants = [
        ("heap", "", false),
        ("indexed heap", "", true),
        ("column store", " WITH (storage = column_store)", false),
        (
            "indexed column store",
            " WITH (storage = column_store)",
            true,
        ),
    ];

    // Act
    let differences = variants.map(|(name, storage, indexed)| {
        let statements = fixture_statements(storage, indexed);
        let setup = statements.iter().map(String::as_str).collect::<Vec<_>>();
        let found = Database::with(&setup).differences(&lifecycle());
        (name, found)
    });

    // Assert
    for (name, found) in differences {
        assert!(found.is_empty(), "{name}: {found}");
    }
}

fn rows(frames: &Frames) -> Vec<String> {
    wire::data_rows(frames)
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| value.unwrap_or_else(|| "NULL".to_owned()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

async fn run_ok(session: &mut WaitingSession, sql: &str) -> Frames {
    let frames = session.run(sql).await;
    assert_eq!(wire::error_code(&frames), None, "{sql}");
    frames
}

/// Binds `portal` to `sql` and returns its first two rows.
async fn suspend(session: &mut WaitingSession, portal: &str, sql: &str) -> Frames {
    session
        .send(vec![
            wire::parse_frame(portal, sql),
            wire::bind_frame(portal, portal, &[]),
            wire::execute_limited_frame(portal, 2),
            wire::sync_frame(),
        ])
        .await;
    session.answer().await
}

async fn resume(session: &mut WaitingSession, portal: &str) -> Frames {
    session
        .send(vec![wire::execute_frame(portal), wire::sync_frame()])
        .await;
    session.answer().await
}

/// Refs #1867. A join with duplicate keys and unmatched rows, and an ordered
/// read, both suspended while another session updates and deletes.
#[test]
fn should_resume_suspended_join_as_well_as_ordered_portals_from_their_snapshot() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let joined = "SELECT i.id, t.region FROM invoice i LEFT JOIN team t \
                  ON i.team_id = t.id AND i.tenant = t.tenant WHERE i.tenant = 7 ORDER BY i.id";

    // Act
    let [first_join, first_ordered, rest_join, rest_ordered, fresh, after_close] = runtime
        .block_on(async {
            let server = wire::spawn_server(limited_cassie(4)).await;
            let mut reader = WaitingSession::connect(server.addr).await;
            let mut writer = WaitingSession::connect(server.addr).await;
            for sql in fixture_statements("", true) {
                run_ok(&mut writer, &sql).await;
            }
            run_ok(&mut reader, "BEGIN ISOLATION LEVEL REPEATABLE READ").await;
            let first_join = suspend(&mut reader, "joined", joined).await;
            let first_ordered = suspend(&mut reader, "ordered", ORDERED).await;
            run_ok(
                &mut writer,
                "UPDATE invoice SET cents = 99, team_id = 4 WHERE id = 2",
            )
            .await;
            run_ok(&mut writer, "DELETE FROM invoice WHERE id = 8").await;
            let rest_join = resume(&mut reader, "joined").await;
            let rest_ordered = resume(&mut reader, "ordered").await;
            let fresh = run_ok(&mut writer, ORDERED).await;
            reader
                .send(vec![
                    wire::close_portal_frame("joined"),
                    wire::close_portal_frame("ordered"),
                    wire::sync_frame(),
                ])
                .await;
            reader.answer().await;
            run_ok(&mut reader, "COMMIT").await;
            let after_close = run_ok(&mut reader, ORDERED).await;
            [
                first_join,
                first_ordered,
                rest_join,
                rest_ordered,
                fresh,
                after_close,
            ]
        });
    runtime.shutdown_background();

    // Assert
    assert_eq!(rows(&first_join), ["1|east", "2|east"]);
    assert_eq!(
        rows(&rest_join),
        ["3|east", "4|NULL", "5|NULL", "7|NULL", "8|east", "9|NULL"]
    );
    assert_eq!(rows(&first_ordered), ORDERED_ROWS[..2]);
    assert_eq!(rows(&rest_ordered), ORDERED_ROWS[2..]);
    let updated = ["7|NULL", "9|-1", "4|10", "2|99", "1|20", "3|-5", "5|10"];
    assert_eq!(rows(&fresh), updated);
    assert_eq!(rows(&after_close), updated);
}
