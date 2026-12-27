//! A transaction that changes a table's schema and then writes to it checks
//! the stored rows and its own rows by the changed schema.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;
use cassie_runtime::CassieError;

struct Case {
    change: &'static str,
    setup: &'static [&'static str],
    /// Run inside the transaction, before the inserts.
    schema: &'static [&'static str],
    /// The table and its unique column after the change.
    table: &'static str,
    column: &'static str,
    /// Whether the rows stored before the transaction are still there.
    keeps_rows: bool,
}

const TABLE: &str =
    "CREATE TABLE items (id INT PRIMARY KEY, code TEXT CONSTRAINT items_code UNIQUE)";
const PLAIN: &str = "CREATE TABLE items (id INT PRIMARY KEY, code TEXT)";
const ROWS: &str = "INSERT INTO items VALUES (1, 'stored'), (2, 'other')";

const EXPRESSION_INDEX: &str = "CREATE UNIQUE INDEX items_code ON items (lower(code))";

const CASES: [Case; 9] = [
    Case {
        change: "rename the table",
        setup: &[TABLE, ROWS],
        schema: &["ALTER TABLE items RENAME TO renamed"],
        table: "renamed",
        column: "code",
        keeps_rows: true,
    },
    Case {
        change: "rename the column",
        setup: &[TABLE, ROWS],
        schema: &["ALTER TABLE items RENAME COLUMN code TO label"],
        table: "items",
        column: "label",
        keeps_rows: true,
    },
    Case {
        change: "add the constraint",
        setup: &[PLAIN, ROWS],
        schema: &["ALTER TABLE items ADD CONSTRAINT items_code UNIQUE (code)"],
        table: "items",
        column: "code",
        keeps_rows: true,
    },
    Case {
        change: "replace the constraint",
        setup: &[TABLE, ROWS],
        schema: &[
            "ALTER TABLE items DROP CONSTRAINT items_code",
            "ALTER TABLE items ADD CONSTRAINT items_code_again UNIQUE (code)",
        ],
        table: "items",
        column: "code",
        keeps_rows: true,
    },
    Case {
        change: "create a unique index",
        setup: &[PLAIN, ROWS],
        schema: &["CREATE UNIQUE INDEX items_code ON items (code)"],
        table: "items",
        column: "code",
        keeps_rows: true,
    },
    Case {
        change: "create a unique expression index",
        setup: &[PLAIN, ROWS],
        schema: &[EXPRESSION_INDEX],
        table: "items",
        column: "code",
        keeps_rows: true,
    },
    Case {
        change: "truncate the table",
        setup: &[TABLE, ROWS],
        schema: &["TRUNCATE items"],
        table: "items",
        column: "code",
        keeps_rows: false,
    },
    Case {
        change: "replace the table",
        setup: &[TABLE, ROWS],
        schema: &["DROP TABLE items", TABLE],
        table: "items",
        column: "code",
        keeps_rows: false,
    },
    Case {
        change: "create the table",
        setup: &[],
        schema: &[TABLE],
        table: "items",
        column: "code",
        keeps_rows: false,
    },
];

fn is_duplicate<T>(case: &Case, result: &Result<T, CassieError>, value: &str) -> bool {
    if case.schema == [EXPRESSION_INDEX] {
        let expected = cassie_runtime::DiagnosticError::new(
            "23505",
            r#"duplicate key value violates unique constraint "items_code""#,
        )
        .with_detail(format!("Key (lower(code))=({value}) already exists."))
        .with_constraint("items", "items_code");
        return matches!(result, Err(CassieError::Diagnostic(error)) if **error == expected);
    }
    matches!(result, Err(CassieError::UniqueViolation { .. }))
}

#[test]
fn should_find_every_duplicate_after_a_schema_change_in_the_same_transaction() {
    for case in &CASES {
        // Arrange
        let fixture = sql_fixture("schema-change-in-transaction", case.setup);
        let insert = |id: u32, code: &str| {
            fixture.execute(&format!(
                "INSERT INTO {} (id, {}) VALUES ({id}, '{code}')",
                case.table, case.column
            ))
        };
        fixture.execute("BEGIN").expect("begin");
        for sql in case.schema {
            fixture
                .execute(sql)
                .unwrap_or_else(|error| panic!("{}: {sql}: {error}", case.change));
        }

        // Act
        fixture.execute("SAVEPOINT before").expect("savepoint");
        let stored = insert(10, "stored");
        fixture
            .execute("ROLLBACK TO SAVEPOINT before")
            .expect("rollback to savepoint");
        let fresh = insert(11, "fresh");
        fixture.execute("SAVEPOINT after").expect("savepoint");
        let staged = insert(12, "fresh");
        fixture
            .execute("ROLLBACK TO SAVEPOINT after")
            .expect("rollback to savepoint");
        fixture.execute("COMMIT").expect("commit");
        let committed = insert(13, "fresh");
        let rows = fixture
            .execute(&format!("SELECT count(*) FROM {}", case.table))
            .expect("count rows")
            .rows()
            .to_vec();

        // Assert
        let change = case.change;
        assert_eq!(
            is_duplicate(case, &stored, "stored"),
            case.keeps_rows,
            "{change}: {stored:?}"
        );
        assert!(fresh.is_ok(), "{change}: {fresh:?}");
        assert!(is_duplicate(case, &staged, "fresh"), "{change}: {staged:?}");
        assert!(
            is_duplicate(case, &committed, "fresh"),
            "{change}: {committed:?}"
        );
        let expected = if case.keeps_rows { 3 } else { 1 };
        assert_eq!(rows, [[Value::Int64(expected)]], "{change}");
    }
}
