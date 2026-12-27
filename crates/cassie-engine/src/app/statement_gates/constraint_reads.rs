//! Statement-local catalog work, independent of elapsed time.

use crate::app::{Cassie, CassieSession};
use crate::catalog::metadata::constraint_list_reads;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

fn fixture() -> (Cassie, CassieSession) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    (cassie, session)
}

fn reads(rows: usize, extra_table: bool) -> [usize; 4] {
    let (cassie, session) = fixture();
    let execute = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    execute("CREATE TABLE t (id INT PRIMARY KEY, v INT NOT NULL)");
    if extra_table {
        execute("CREATE TABLE other (id INT PRIMARY KEY, v INT NOT NULL)");
    }
    let values = (1..=rows)
        .map(|id| format!("({id}, 0)"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut work = [0; 4];
    for (count, sql) in work.iter_mut().zip([
        format!("INSERT INTO t VALUES {values}"),
        format!("INSERT INTO t SELECT i, 1 FROM generate_series(1, {rows}) AS g(i)"),
        "UPDATE t SET v = v + 1".to_owned(),
        "DELETE FROM t".to_owned(),
    ]) {
        if sql.contains("SELECT") {
            execute("DELETE FROM t");
        }
        let before = constraint_list_reads();
        let result = execute(&sql);
        *count = constraint_list_reads() - before;
        assert!(result.command().ends_with(&format!(" {rows}")), "{sql}");
    }
    cassie.shutdown();
    work
}

/// Refs #2068. Count list reads, including borrowed lists in the FK visitor.
#[test]
fn should_read_constraint_lists_once_per_statement_as_rows_and_tables_vary() {
    // Arrange
    let one = reads(1, false);

    // Act
    let many = reads(3, false);
    let unrelated = reads(3, true);

    // Assert
    assert!(one.iter().all(|count| *count > 0), "{one:?}");
    assert_eq!(many, one, "INSERT, INSERT SELECT, UPDATE, DELETE");
    assert_eq!(unrelated, one, "an unrelated table must add no reads");
}

/// Refs #2068.
#[test]
fn should_find_cross_schema_children_after_the_foreign_key_changes() {
    // Arrange
    let (cassie, session) = fixture();
    let execute = |sql: &str| cassie.execute_sql(&session, sql, vec![]);
    for sql in [
        "CREATE SCHEMA tenant",
        "CREATE TABLE public.parent (id INT PRIMARY KEY)",
        "CREATE TABLE tenant.child (id INT PRIMARY KEY, p INT)",
        "INSERT INTO public.parent VALUES (1), (2)",
        "INSERT INTO tenant.child VALUES (1, 2)",
        "ALTER TABLE tenant.child ADD CONSTRAINT child_parent FOREIGN KEY (p) REFERENCES public.parent (id)",
    ] {
        execute(sql).unwrap();
    }

    // Act
    let restricted = execute("DELETE FROM public.parent").unwrap_err();
    execute("ALTER TABLE tenant.child DROP CONSTRAINT child_parent").unwrap();
    let deleted = execute("DELETE FROM public.parent").unwrap();

    // Assert
    assert_eq!(restricted.sql_state(), "23503");
    assert_eq!(deleted.command(), "DELETE 2");
}

/// Refs #2068.
#[test]
fn should_validate_each_batch_with_its_own_transaction_schema() {
    // Arrange
    let (cassie, session) = fixture();
    let execute = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    execute("CREATE TABLE t (id INT PRIMARY KEY)");
    execute("BEGIN");
    execute("ALTER TABLE t ADD COLUMN n INT NOT NULL DEFAULT 5");

    // Act
    execute("INSERT INTO t (id) VALUES (1), (2)");
    let pending = execute("SELECT n FROM t ORDER BY id");
    execute("ROLLBACK");
    execute("INSERT INTO t VALUES (3), (4)");
    let committed = execute("SELECT * FROM t ORDER BY id");

    // Assert
    assert_eq!(pending.rows(), [[Value::Int64(5)], [Value::Int64(5)]]);
    assert_eq!(committed.rows(), [[Value::Int64(3)], [Value::Int64(4)]]);
}
