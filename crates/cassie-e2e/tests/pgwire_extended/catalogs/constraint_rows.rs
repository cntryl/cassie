//! One `pg_constraint` row for each constraint, and foreign key actions in its
//! definition (#2084). The expected rows are those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: &[&str] = &[
    "CREATE TABLE target (id INT PRIMARY KEY)",
    "CREATE TABLE linked (id INT PRIMARY KEY, pid INT, CONSTRAINT linked_pid FOREIGN KEY (pid) \
     REFERENCES target(id) ON DELETE SET NULL ON UPDATE CASCADE)",
    "ALTER TABLE linked ADD CONSTRAINT linked_id FOREIGN KEY (id) REFERENCES target(id) \
     ON DELETE SET DEFAULT ON UPDATE RESTRICT",
    "CREATE TABLE pair (a INT, b INT, c INT, d INT, PRIMARY KEY (b, a), UNIQUE (d, c))",
];

/// The rows of `query` after the statements of `SETUP`.
fn answer(query: &'static str) -> Rows {
    with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for statement in SETUP {
            admin.rows(statement).await;
        }
        admin.rows(query).await
    })
}

fn cells(rows: &[&[Option<&str>]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|cell| cell.map(str::to_string)).collect())
        .collect()
}

#[test]
fn should_print_the_actions_of_a_foreign_key() {
    // Arrange
    let query = "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'linked'::regclass AND contype = 'f' ORDER BY 1";

    // Act
    let rows = answer(query);

    // Assert
    assert_eq!(
        rows,
        cells(&[
            &[
                Some("linked_id"),
                Some(
                    "FOREIGN KEY (id) REFERENCES target(id) ON UPDATE RESTRICT \
                     ON DELETE SET DEFAULT",
                ),
            ],
            &[
                Some("linked_pid"),
                Some(
                    "FOREIGN KEY (pid) REFERENCES target(id) ON UPDATE CASCADE \
                     ON DELETE SET NULL",
                ),
            ],
        ])
    );
}

#[test]
fn should_list_a_key_over_several_columns_once() {
    // Arrange
    let query =
        "SELECT conname, contype, conkey::text, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'pair'::regclass AND contype IN ('p', 'u') ORDER BY 1";

    // Act
    let rows = answer(query);

    // Assert
    assert_eq!(
        rows,
        cells(&[
            &[
                Some("pair_d_c_key"),
                Some("u"),
                Some("{4,3}"),
                Some("UNIQUE (d, c)"),
            ],
            &[
                Some("pair_pkey"),
                Some("p"),
                Some("{2,1}"),
                Some("PRIMARY KEY (b, a)"),
            ],
        ])
    );
}
