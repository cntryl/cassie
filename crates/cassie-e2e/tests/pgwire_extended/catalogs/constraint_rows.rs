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

/// Names that have to be quoted; `id` and `ID` differ only in case.
const QUOTED: &[&str] = &[
    r#"CREATE TABLE "Cap T" ("Id" INT PRIMARY KEY, "User Name" INT UNIQUE)"#,
    r#"CREATE TABLE "Kid" ("Ref" INT REFERENCES "Cap T"("Id"), "Other Ref" INT,
     id INT PRIMARY KEY, "ID" INT UNIQUE,
     FOREIGN KEY ("Other Ref") REFERENCES "Cap T" ("User Name"))"#,
];

/// UNIQUE constraints that share columns with a primary key. PostgreSQL merges
/// into the key only one over the key's columns in the key's order.
const OVERLAPPING: &[&str] = &[
    "CREATE TABLE cross_key (z INT, y INT, n INT, PRIMARY KEY (z, y), UNIQUE (n, y))",
    "CREATE TABLE doubled (id INT PRIMARY KEY UNIQUE)",
    "CREATE TABLE inside (a INT, b INT, PRIMARY KEY (a, b), UNIQUE (b))",
    "ALTER TABLE inside ADD CONSTRAINT inside_a UNIQUE (a)",
    "CREATE TABLE lone (id INT PRIMARY KEY, n INT, UNIQUE (id, n))",
    "CREATE TABLE repeated (a INT, b INT, PRIMARY KEY (a, b), UNIQUE (a, b))",
    "CREATE TABLE turned (a INT, b INT, PRIMARY KEY (a, b), UNIQUE (b, a))",
];

/// The rows of `query` after the statements of `SETUP`.
fn answer(query: &'static str) -> Rows {
    answer_after(SETUP, query)
}

/// The rows of `query` after the statements of `setup`.
fn answer_after(setup: &'static [&'static str], query: &'static str) -> Rows {
    with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for statement in setup {
            admin.rows(statement).await;
        }
        admin.rows(query).await
    })
}

/// Rows without a `NULL`.
fn texts<const WIDTH: usize>(rows: &[[&str; WIDTH]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|cell| Some((*cell).to_owned())).collect())
        .collect()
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

#[test]
fn should_number_the_key_columns_whose_names_need_quotes() {
    // Arrange
    let query = r#"SELECT conname, conkey::text, confkey::text FROM pg_constraint
        WHERE conrelid IN ('"Cap T"'::regclass, '"Kid"'::regclass)
        AND contype IN ('p', 'u', 'f') ORDER BY 1"#;

    // Act
    let rows = answer_after(QUOTED, query);

    // Assert
    assert_eq!(
        rows,
        cells(&[
            &[Some("Cap T_User Name_unique"), Some("{2}"), None],
            &[Some("Cap T_pkey"), Some("{1}"), None],
            &[Some("Kid_ID_unique"), Some("{4}"), None],
            &[Some("Kid_Other Ref_foreign_key"), Some("{2}"), Some("{2}")],
            &[Some("Kid_Ref_foreign_key"), Some("{1}"), Some("{1}")],
            &[Some("Kid_pkey"), Some("{3}"), None],
        ])
    );
}

#[test]
fn should_name_the_referenced_constraint_of_a_quoted_column() {
    // Arrange
    let query = "SELECT constraint_name, unique_constraint_name \
         FROM information_schema.referential_constraints ORDER BY 1";

    // Act
    let rows = answer_after(QUOTED, query);

    // Assert
    assert_eq!(
        rows,
        cells(&[
            &[
                Some("Kid_Other Ref_foreign_key"),
                Some("Cap T_User Name_unique"),
            ],
            &[Some("Kid_Ref_foreign_key"), Some("Cap T_Id_primary_key"),],
        ])
    );
}

#[test]
fn should_list_a_unique_constraint_that_shares_key_columns() {
    // Arrange
    let query =
        "SELECT conname, contype, conkey::text, pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE contype IN ('p', 'u') ORDER BY 1";

    // Act
    let rows = answer_after(OVERLAPPING, query);

    // Assert
    let expected = [
        ["cross_key_n_y_key", "u", "{3,2}", "UNIQUE (n, y)"],
        ["cross_key_pkey", "p", "{1,2}", "PRIMARY KEY (z, y)"],
        ["doubled_pkey", "p", "{1}", "PRIMARY KEY (id)"],
        ["inside_a", "u", "{1}", "UNIQUE (a)"],
        ["inside_b_unique", "u", "{2}", "UNIQUE (b)"],
        ["inside_pkey", "p", "{1,2}", "PRIMARY KEY (a, b)"],
        ["lone_id_n_key", "u", "{1,2}", "UNIQUE (id, n)"],
        ["lone_pkey", "p", "{1}", "PRIMARY KEY (id)"],
        ["repeated_pkey", "p", "{1,2}", "PRIMARY KEY (a, b)"],
        ["turned_b_a_key", "u", "{2,1}", "UNIQUE (b, a)"],
        ["turned_pkey", "p", "{1,2}", "PRIMARY KEY (a, b)"],
    ];
    assert_eq!(rows, texts(&expected));
}

#[test]
fn should_report_the_columns_of_a_unique_constraint_that_shares_key_columns() {
    // Arrange
    let query = "SELECT constraint_name, column_name, ordinal_position \
         FROM information_schema.key_column_usage \
         WHERE table_name IN ('cross_key', 'inside') ORDER BY 1, 3";

    // Act
    let rows = answer_after(OVERLAPPING, query);

    // Assert
    let expected = [
        ["cross_key_n_y_key", "n", "1"],
        ["cross_key_n_y_key", "y", "2"],
        ["cross_key_pkey", "z", "1"],
        ["cross_key_pkey", "y", "2"],
        ["inside_a", "a", "1"],
        ["inside_b_unique", "b", "1"],
        ["inside_pkey", "a", "1"],
        ["inside_pkey", "b", "2"],
    ];
    assert_eq!(rows, texts(&expected));
}

#[test]
fn should_type_a_unique_constraint_that_shares_key_columns() {
    // Arrange
    let query = "SELECT constraint_name, constraint_type \
         FROM information_schema.table_constraints \
         WHERE table_name IN ('cross_key', 'inside') \
         AND constraint_type IN ('PRIMARY KEY', 'UNIQUE') ORDER BY 1";

    // Act
    let rows = answer_after(OVERLAPPING, query);

    // Assert
    let expected = [
        ["cross_key_n_y_key", "UNIQUE"],
        ["cross_key_pkey", "PRIMARY KEY"],
        ["inside_a", "UNIQUE"],
        ["inside_b_unique", "UNIQUE"],
        ["inside_pkey", "PRIMARY KEY"],
    ];
    assert_eq!(rows, texts(&expected));
}
