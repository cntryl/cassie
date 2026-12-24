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

fn assert_rows(name: &str, query: &str, expected: &[&[Option<&str>]]) {
    with_wire_fixture(name, |fixture| async move {
        // Arrange
        let mut admin = fixture.connect().await;
        for statement in SETUP {
            admin.rows(statement).await;
        }

        // Act
        let rows = admin.rows(query).await;

        // Assert
        let expected: Rows = expected
            .iter()
            .map(|row| row.iter().map(|cell| cell.map(str::to_string)).collect())
            .collect();
        assert_eq!(rows, expected, "{query}");
    });
}

#[test]
fn should_print_the_actions_of_a_foreign_key() {
    assert_rows(
        "constraint_actions",
        "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'linked'::regclass AND contype = 'f' ORDER BY 1",
        &[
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
        ],
    );
}

#[test]
fn should_list_a_key_over_several_columns_once() {
    assert_rows(
        "constraint_composite_rows",
        "SELECT conname, contype, conkey::text, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'pair'::regclass AND contype IN ('p', 'u') ORDER BY 1",
        &[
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
        ],
    );
}
