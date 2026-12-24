//! The usual forms of an inline `REFERENCES` (#2158) make the constraint that
//! the table form makes. The expected behavior is that of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const PARENT: &str = "CREATE TABLE p (id INT PRIMARY KEY, code TEXT UNIQUE)";

/// An inline declaration of `pid`, the other constraints of the column, and the
/// table constraint that says the same. `{t}` stands for the table name.
const FORMS: [(&str, &str, &str); 11] = [
    (
        "REFERENCES p(id) ON DELETE CASCADE",
        "",
        "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE CASCADE",
    ),
    (
        "REFERENCES p (id)",
        "",
        "FOREIGN KEY (pid) REFERENCES p(id)",
    ),
    ("REFERENCES p", "", "FOREIGN KEY (pid) REFERENCES p(id)"),
    (
        "REFERENCES p(id) ON UPDATE CASCADE ON DELETE SET NULL",
        "",
        "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE SET NULL ON UPDATE CASCADE",
    ),
    (
        "REFERENCES p ON DELETE RESTRICT ON UPDATE SET DEFAULT",
        "",
        "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE RESTRICT ON UPDATE SET DEFAULT",
    ),
    (
        "REFERENCES p(id)ON DELETE CASCADE",
        "",
        "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE CASCADE",
    ),
    (
        "REFERENCES public.p MATCH SIMPLE ON DELETE NO ACTION",
        "",
        "FOREIGN KEY (pid) REFERENCES public.p(id)",
    ),
    (
        "CONSTRAINT {t}_named REFERENCES p ON DELETE CASCADE",
        "",
        "CONSTRAINT {t}_named FOREIGN KEY (pid) REFERENCES p(id) ON DELETE CASCADE",
    ),
    (
        "NOT NULL REFERENCES p UNIQUE",
        "NOT NULL UNIQUE",
        "FOREIGN KEY (pid) REFERENCES p(id)",
    ),
    (
        "CHECK (pid > 0) NOT NULL REFERENCES p ON UPDATE CASCADE DEFAULT 1",
        "CHECK (pid > 0) NOT NULL DEFAULT 1",
        "FOREIGN KEY (pid) REFERENCES p(id) ON UPDATE CASCADE",
    ),
    (
        "REFERENCES p ON DELETE CASCADE CHECK (pid > 0) NULL",
        "CHECK (pid > 0)",
        "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE CASCADE",
    ),
];

/// The constraints of `table`, with the table name in their names replaced.
async fn constraints(admin: &mut WireSession, table: &str) -> Rows {
    let query = format!(
        "SELECT contype, conname, conkey::text, confkey::text, pg_get_constraintdef(oid) \
         FROM pg_constraint WHERE conrelid = '{table}'::regclass ORDER BY 1, 2"
    );
    let mut rows = admin.rows(&query).await;
    for row in &mut rows {
        if let Some(name) = &mut row[1] {
            *name = name.replace(table, "child");
        }
    }
    rows
}

fn table(rows: &[&[Option<&str>]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
        .collect()
}

#[test]
fn should_make_the_constraint_of_the_table_form() {
    // Arrange
    let forms = FORMS;

    // Act
    let made = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(PARENT).await;
        let mut made = Vec::new();
        for (index, (inline, column, constraint)) in forms.into_iter().enumerate() {
            let first = format!("inline{index}");
            let second = format!("table{index}");
            let inline_form = format!("CREATE TABLE {first} (k INT, pid INT {inline})");
            admin.rows(&inline_form.replace("{t}", &first)).await;
            let table_form =
                format!("CREATE TABLE {second} (k INT, pid INT {column}, {constraint})");
            admin.rows(&table_form.replace("{t}", &second)).await;
            made.push((
                inline,
                constraints(&mut admin, &first).await,
                constraints(&mut admin, &second).await,
            ));
        }
        made
    });

    // Assert
    for (inline, from_column, from_table) in made {
        assert!(
            from_column.iter().any(|row| row[0].as_deref() == Some("f")),
            "{inline}"
        );
        assert_eq!(from_column, from_table, "{inline}");
    }
}

#[test]
fn should_print_the_actions_of_an_inline_reference() {
    // Arrange
    let cases = [
        (
            "REFERENCES p(id) ON DELETE CASCADE",
            "FOREIGN KEY (pid) REFERENCES p(id) ON DELETE CASCADE",
        ),
        ("REFERENCES p (id)", "FOREIGN KEY (pid) REFERENCES p(id)"),
        ("REFERENCES p", "FOREIGN KEY (pid) REFERENCES p(id)"),
        (
            "REFERENCES public.p(id) ON UPDATE CASCADE ON DELETE SET NULL",
            "FOREIGN KEY (pid) REFERENCES p(id) ON UPDATE CASCADE ON DELETE SET NULL",
        ),
        (
            "REFERENCES p ON DELETE RESTRICT ON UPDATE SET DEFAULT",
            "FOREIGN KEY (pid) REFERENCES p(id) ON UPDATE SET DEFAULT ON DELETE RESTRICT",
        ),
    ];

    // Act
    let printed = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.rows(PARENT).await;
        let mut printed = Vec::new();
        for (index, (inline, _)) in cases.into_iter().enumerate() {
            admin
                .rows(&format!("CREATE TABLE d{index} (pid INT {inline})"))
                .await;
            let definition = format!(
                "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
                 WHERE conrelid = 'd{index}'::regclass AND contype = 'f'"
            );
            printed.push(admin.rows(&definition).await);
        }
        printed
    });

    // Assert
    let expected: Vec<Rows> = cases
        .iter()
        .map(|(_, definition)| table(&[&[Some(*definition)]]))
        .collect();
    assert_eq!(printed, expected);
}

#[test]
fn should_run_the_actions_of_an_inline_reference() {
    // Arrange
    let setup = [
        PARENT,
        "INSERT INTO p (id) VALUES (1), (2), (3)",
        "CREATE TABLE gone (k INT, pid INT REFERENCES p ON DELETE CASCADE)",
        "CREATE TABLE cleared (k INT, pid INT REFERENCES p (id) ON DELETE SET NULL)",
        "CREATE TABLE moved (k INT, pid INT REFERENCES p(id) ON UPDATE CASCADE)",
        "CREATE TABLE tree (up INT REFERENCES tree ON DELETE CASCADE, id INT PRIMARY KEY)",
        "INSERT INTO gone VALUES (1, 1), (2, 2)",
        "INSERT INTO cleared VALUES (1, 1), (2, 2)",
        "INSERT INTO moved VALUES (1, 3)",
        "INSERT INTO tree VALUES (NULL, 1)",
        "INSERT INTO tree VALUES (1, 2)",
        "INSERT INTO tree VALUES (2, 3)",
    ];

    // Act
    let left = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in setup {
            admin.rows(sql).await;
        }
        admin.rows("DELETE FROM p WHERE id = 1").await;
        admin.rows("UPDATE p SET id = 30 WHERE id = 3").await;
        admin.rows("DELETE FROM tree WHERE id = 1").await;
        [
            admin.rows("SELECT k, pid FROM gone ORDER BY k").await,
            admin.rows("SELECT k, pid FROM cleared ORDER BY k").await,
            admin.rows("SELECT k, pid FROM moved").await,
            admin.rows("SELECT id FROM tree").await,
        ]
    });

    // Assert
    assert_eq!(
        left,
        [
            table(&[&[Some("2"), Some("2")]]),
            table(&[&[Some("1"), None], &[Some("2"), Some("2")]]),
            table(&[&[Some("1"), Some("30")]]),
            Rows::new(),
        ]
    );
}

#[test]
fn should_take_the_primary_key_when_no_column_is_named() {
    // Arrange
    let setup = [
        "CREATE SCHEMA app",
        "CREATE TABLE app.q (ident INT PRIMARY KEY)",
        "CREATE TABLE \"Other Table\" (\"Key\" INT PRIMARY KEY, other INT)",
        "CREATE TABLE plain (id INT PRIMARY KEY)",
        "INSERT INTO app.q VALUES (5)",
        "INSERT INTO \"Other Table\" VALUES (5, 1)",
        "INSERT INTO plain VALUES (5)",
        "CREATE TABLE qualified (pid INT REFERENCES app.q)",
        "CREATE TABLE quoted (pid INT REFERENCES \"Other Table\")",
        "CREATE TABLE by_table (pid INT, FOREIGN KEY (pid) REFERENCES plain)",
        "CREATE TABLE added_column (k INT)",
        "ALTER TABLE added_column ADD COLUMN pid INT REFERENCES plain ON DELETE CASCADE",
        "CREATE TABLE added_constraint (pid INT)",
        "ALTER TABLE added_constraint ADD CONSTRAINT added_fk FOREIGN KEY (pid) REFERENCES plain",
        "CREATE TABLE selfish (id INT PRIMARY KEY, pid INT REFERENCES selfish)",
        "CREATE TABLE keyed (pid INT REFERENCES keyed, id INT, PRIMARY KEY (id))",
    ];
    let inserts = [
        ("INSERT INTO qualified (pid) VALUES (9)", Some("23503")),
        ("INSERT INTO qualified (pid) VALUES (5)", None),
        ("INSERT INTO quoted (pid) VALUES (9)", Some("23503")),
        ("INSERT INTO quoted (pid) VALUES (5)", None),
        ("INSERT INTO by_table (pid) VALUES (9)", Some("23503")),
        ("INSERT INTO by_table (pid) VALUES (5)", None),
        ("INSERT INTO added_column (pid) VALUES (9)", Some("23503")),
        ("INSERT INTO added_column (pid) VALUES (5)", None),
        (
            "INSERT INTO added_constraint (pid) VALUES (9)",
            Some("23503"),
        ),
        ("INSERT INTO added_constraint (pid) VALUES (5)", None),
        ("INSERT INTO selfish (id, pid) VALUES (1, 9)", Some("23503")),
        ("INSERT INTO selfish (id, pid) VALUES (1, NULL)", None),
        ("INSERT INTO keyed (id, pid) VALUES (1, 9)", Some("23503")),
        ("INSERT INTO keyed (id, pid) VALUES (1, NULL)", None),
    ];

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in setup {
            admin.rows(sql).await;
        }
        let mut outcomes = Vec::new();
        for (sql, _) in inserts {
            outcomes.push((sql, wire::error_code(&admin.frames(sql).await)));
        }
        outcomes
    });

    // Assert
    let expected: Vec<_> = inserts
        .iter()
        .map(|(sql, code)| (*sql, code.map(str::to_owned)))
        .collect();
    assert_eq!(outcomes, expected);
}

/// Runs `setup`, then each statement of `refused`, and returns their `SQLSTATE`
/// with the number of foreign keys that exist afterwards.
fn refusals<const N: usize>(
    setup: &'static [&'static str],
    refused: [(&'static str, &'static str); N],
) -> (Vec<(&'static str, Option<String>)>, Rows) {
    with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        for sql in setup {
            admin.rows(sql).await;
        }
        let mut outcomes = Vec::new();
        for (sql, _) in refused {
            outcomes.push((sql, wire::error_code(&admin.frames(sql).await)));
        }
        let keys = admin
            .rows("SELECT count(*) FROM pg_constraint WHERE contype = 'f'")
            .await;
        (outcomes, keys)
    })
}

fn expected_refusals<const N: usize>(
    refused: [(&'static str, &'static str); N],
) -> (Vec<(&'static str, Option<String>)>, Rows) {
    let outcomes = refused
        .iter()
        .map(|(sql, code)| (*sql, Some((*code).to_owned())))
        .collect();
    (outcomes, table(&[&[Some("0")]]))
}

#[test]
fn should_refuse_a_column_less_reference_without_a_primary_key() {
    // Arrange
    let refused = [
        ("CREATE TABLE c (pid INT REFERENCES nokey)", "42704"),
        (
            "CREATE TABLE c (pid INT, FOREIGN KEY (pid) REFERENCES nokey)",
            "42704",
        ),
        (
            "ALTER TABLE nokey ADD COLUMN pid INT REFERENCES nokey",
            "42704",
        ),
        ("CREATE TABLE c (pid INT REFERENCES c)", "42704"),
        ("CREATE TABLE c (pid INT REFERENCES pair)", "42830"),
        ("CREATE TABLE c (pid INT REFERENCES missing)", "42P01"),
    ];

    // Act
    let outcome = refusals(
        &[
            "CREATE TABLE nokey (x INT)",
            "CREATE TABLE pair (a INT, b INT, PRIMARY KEY (a, b))",
        ],
        refused,
    );

    // Assert
    assert_eq!(outcome, expected_refusals(refused));
}

#[test]
fn should_refuse_the_reference_clauses_outside_the_contract() {
    // Arrange
    let refused = [
        ("CREATE TABLE c (pid INT REFERENCES p MATCH FULL)", "0A000"),
        ("CREATE TABLE c (pid INT REFERENCES p DEFERRABLE)", "0A000"),
        (
            "CREATE TABLE c (pid INT REFERENCES p(id) ON DELETE CASCADE INITIALLY DEFERRED)",
            "0A000",
        ),
        (
            "CREATE TABLE c (pid INT REFERENCES p NOT DEFERRABLE)",
            "0A000",
        ),
        (
            "CREATE TABLE c (pid INT, FOREIGN KEY (pid) REFERENCES p DEFERRABLE)",
            "0A000",
        ),
        (
            "CREATE TABLE c (pid INT REFERENCES p ON DELETE CASCADE ON DELETE SET NULL)",
            "42601",
        ),
        ("CREATE TABLE c (pid INT REFERENCES p ON DELETE)", "42601"),
    ];

    // Act
    let outcome = refusals(&[PARENT], refused);

    // Assert
    assert_eq!(outcome, expected_refusals(refused));
}
