//! A prepared upsert calculates with `EXCLUDED` as with the stored row (#2424).
//! The expected values are those of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::with_wire_fixture;

const INT4: i32 = 23;
const NUMERIC: i32 = 1700;

const UPSERT: &str = "INSERT INTO ac (id, n, m) VALUES ($1, $2, $3) ON CONFLICT (id) DO UPDATE \
     SET n = ac.n + excluded.n * 2, m = excluded.m * $4 \
     WHERE excluded.n * 2 > $5 RETURNING n, m, r * 2";

#[test]
fn should_calculate_with_excluded_in_a_prepared_upsert() {
    // Arrange
    let setup = [
        "CREATE TABLE ac (id INT PRIMARY KEY, n NUMERIC, m NUMERIC(10,2), r REAL DEFAULT 0.5)",
        "INSERT INTO ac (id, n, m) VALUES (1, 10, 10)",
    ];
    let parameters = [
        ["1", "2.5", "3", "2", "1"],
        ["1", "0.25", "4", "2", "1"],
        ["1", "-1.5", "0.125", "3", "-4"],
        ["2", "2.5", "3", "2", "1"],
    ];

    // Act
    let (returned, held) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in setup {
            session.rows(sql).await;
        }
        let types = [INT4, NUMERIC, NUMERIC, INT4, NUMERIC];
        let prepared = session
            .exchange(vec![
                wire::parse_frame_with_types("upsert", UPSERT, &types),
                wire::sync_frame(),
            ])
            .await;
        assert_eq!(wire::error_code(&prepared), None, "{UPSERT}");
        let mut returned = Vec::new();
        for (position, values) in parameters.iter().enumerate() {
            // The third one runs in a transaction.
            let in_transaction = position == 2;
            if in_transaction {
                session.rows("BEGIN").await;
            }
            let frames = session
                .exchange(vec![
                    wire::bind_frame("", "upsert", values),
                    wire::execute_frame(""),
                    wire::sync_frame(),
                ])
                .await;
            assert_eq!(wire::error_code(&frames), None, "{values:?}");
            returned.push(wire::data_rows(&frames));
            if in_transaction {
                session.rows("COMMIT").await;
            }
        }
        let held = session.rows("SELECT id, n, m FROM ac ORDER BY id").await;
        (returned, held)
    });

    // Assert
    let row = |texts: [&str; 3]| vec![texts.map(|text| Some(text.to_owned())).to_vec()];
    assert_eq!(
        returned,
        [
            row(["15.0", "6.00", "1"]),
            Vec::new(),
            row(["12.0", "0.39", "1"]),
            row(["2.5", "3.00", "1"]),
        ]
    );
    assert_eq!(
        held,
        [row(["1", "12.0", "0.39"]), row(["2", "2.5", "3.00"])].concat()
    );
}
