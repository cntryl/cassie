//! Rows that `ON DELETE` and `ON UPDATE` actions change belong to the writing
//! transaction, like rows that a statement changes itself (#2026). The child
//! tables have no single-column key, so no unique key protects their rows.

use super::support_sql as support;
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use std::sync::Arc;
use std::thread::{Scope, ScopedJoinHandle};

const PRODUCTS: &str = "CREATE TABLE products (id INT PRIMARY KEY, code INT UNIQUE)";
const SEED_PRODUCTS: &str = "INSERT INTO products VALUES (1, 100), (2, 200)";
const BUMP: &str = "UPDATE order_lines SET qty = 5 WHERE order_id = 1 AND line_no = 1";
const DELETE_PRODUCT: &str = "DELETE FROM products WHERE id = 1";
const LINES: &str = "SELECT qty, product_id FROM order_lines ORDER BY line_no";

type Outcome = Result<(), String>;

struct Tables {
    cassie: Arc<Cassie>,
    first: CassieSession,
    second: CassieSession,
}

impl Tables {
    fn new(setup: &[&str]) -> Self {
        let cassie = Arc::new(support::new_in_memory_cassie().expect("cassie"));
        cassie.startup().expect("startup");
        let tables = Self {
            first: cassie.create_session("tester", None),
            second: cassie.create_session("tester", None),
            cassie,
        };
        for sql in setup {
            tables.run(&tables.first, sql);
        }
        tables
    }

    /// Products with one order line for product 1, whose foreign key has `action`.
    fn order_lines(action: &str) -> Self {
        let lines = format!(
            "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, \
             product_id INT DEFAULT 2, PRIMARY KEY (order_id, line_no), \
             FOREIGN KEY (product_id) REFERENCES products (id) {action})"
        );
        Self::new(&[
            PRODUCTS,
            &lines,
            SEED_PRODUCTS,
            "INSERT INTO order_lines VALUES (1, 1, 1, 1)",
        ])
    }

    fn run(&self, session: &CassieSession, sql: &str) {
        self.outcome(session, sql).expect(sql);
    }

    fn outcome(&self, session: &CassieSession, sql: &str) -> Outcome {
        self.cassie
            .execute_sql(session, sql, vec![])
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        let reader = self.cassie.create_session("tester", None);
        let result = self.cassie.execute_sql(&reader, sql, vec![]).expect(sql);
        result.rows().to_vec()
    }

    fn waiting(&self) -> u64 {
        let waiting = &self.cassie.metrics()["transactions"]["unique_waiters"];
        waiting.as_u64().expect("waiting writers")
    }

    /// Starts `sql` and returns once it has ended or waits for a transaction.
    fn start<'scope>(
        &'scope self,
        scope: &'scope Scope<'scope, '_>,
        session: &'scope CassieSession,
        sql: &'scope str,
    ) -> ScopedJoinHandle<'scope, Outcome> {
        let waiting = self.waiting();
        let worker = scope.spawn(move || self.outcome(session, sql));
        while !worker.is_finished() && self.waiting() == waiting {
            std::thread::yield_now();
        }
        worker
    }

    /// Runs `statement` while `owner` holds its transaction, and ends that
    /// transaction with `end` once the statement waits or has ended. Returns
    /// whether it waited, and how it ended.
    fn beside(
        &self,
        owner: &CassieSession,
        other: &CassieSession,
        statement: &str,
        end: &str,
    ) -> (bool, Outcome) {
        std::thread::scope(|scope| {
            let worker = self.start(scope, other, statement);
            let waited = !worker.is_finished();
            self.run(owner, end);
            (waited, worker.join().expect("worker"))
        })
    }

    /// Runs `change` in an open transaction of the first session and the bump
    /// of the child row beside it.
    fn bump_beside(&self, change: &str, end: &str) -> (bool, Outcome) {
        self.run(&self.first, "BEGIN");
        self.run(&self.first, change);
        self.beside(&self.first, &self.second, BUMP, end)
    }
}

fn int(value: i64) -> Value {
    Value::Int64(value)
}

#[test]
fn should_keep_a_child_update_made_beside_on_delete_set_null() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");

    // Act
    let bump = tables.bump_beside(DELETE_PRODUCT, "COMMIT");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), Value::Null]])
    );
}

#[test]
fn should_keep_a_child_update_made_beside_on_delete_set_default() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET DEFAULT");

    // Act
    let bump = tables.bump_beside(DELETE_PRODUCT, "COMMIT");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), int(2)]])
    );
}

#[test]
fn should_leave_no_row_to_an_update_that_waited_for_on_delete_cascade() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE CASCADE");

    // Act
    let bump = tables.bump_beside(DELETE_PRODUCT, "COMMIT");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), Vec::<Vec<Value>>::new())
    );
}

#[test]
fn should_keep_a_child_update_made_beside_on_update_cascade() {
    // Arrange
    let tables = Tables::order_lines("ON UPDATE CASCADE");

    // Act
    let bump = tables.bump_beside("UPDATE products SET id = 7 WHERE id = 1", "COMMIT");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), int(7)]])
    );
}

#[test]
fn should_let_a_child_update_apply_after_the_cascade_rolls_back() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");

    // Act
    let bump = tables.bump_beside(DELETE_PRODUCT, "ROLLBACK");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), int(1)]])
    );
}

#[test]
fn should_keep_a_child_update_made_beside_a_merge_delete() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "CREATE TABLE removed (id INT)");
    tables.run(&tables.first, "INSERT INTO removed VALUES (1)");

    // Act
    let bump = tables.bump_beside(
        "MERGE INTO products USING removed ON products.id = removed.id \
         WHEN MATCHED THEN DELETE",
        "COMMIT",
    );

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), Value::Null]])
    );
}

#[test]
fn should_keep_a_child_update_made_beside_a_cascade_of_a_delete_inside_with() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);

    // Act
    let delete = tables.beside(
        &tables.first,
        &tables.second,
        "WITH gone AS (DELETE FROM products WHERE id = 1 RETURNING id) SELECT id FROM gone",
        "COMMIT",
    );

    // Assert
    assert_eq!(
        (delete, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), Value::Null]])
    );
}

#[test]
fn should_keep_a_child_update_made_beside_a_cascading_upsert() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, product_code INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (product_code) REFERENCES products (code) ON UPDATE CASCADE)",
        SEED_PRODUCTS,
        "INSERT INTO order_lines VALUES (1, 1, 1, 100)",
    ]);

    // Act
    let bump = tables.bump_beside(
        "INSERT INTO products VALUES (1, 100) ON CONFLICT (id) DO UPDATE SET code = 101",
        "COMMIT",
    );

    // Assert
    assert_eq!(
        (
            bump,
            tables.rows("SELECT qty, product_code FROM order_lines")
        ),
        ((true, Ok(())), vec![vec![int(5), int(101)]])
    );
}

#[test]
fn should_keep_a_grandchild_update_made_beside_two_levels_of_delete_actions() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE variants (id INT PRIMARY KEY, product_id INT, \
         FOREIGN KEY (product_id) REFERENCES products (id) ON DELETE CASCADE)",
        "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, variant_id INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (variant_id) REFERENCES variants (id) ON DELETE SET NULL)",
        SEED_PRODUCTS,
        "INSERT INTO variants VALUES (10, 1)",
        "INSERT INTO order_lines VALUES (1, 1, 1, 10)",
    ]);

    // Act
    let bump = tables.bump_beside(DELETE_PRODUCT, "COMMIT");

    // Assert
    assert_eq!(
        (
            bump,
            tables.rows("SELECT qty, variant_id FROM order_lines"),
            tables.rows("SELECT id FROM variants")
        ),
        (
            (true, Ok(())),
            vec![vec![int(5), Value::Null]],
            Vec::<Vec<Value>>::new()
        )
    );
}

#[test]
fn should_keep_a_grandchild_update_made_beside_two_levels_of_update_cascades() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE variants (product_id INT UNIQUE, \
         FOREIGN KEY (product_id) REFERENCES products (id) ON UPDATE CASCADE)",
        "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, product_id INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (product_id) REFERENCES variants (product_id) ON UPDATE CASCADE)",
        SEED_PRODUCTS,
        "INSERT INTO variants VALUES (1)",
        "INSERT INTO order_lines VALUES (1, 1, 1, 1)",
    ]);

    // Act
    let bump = tables.bump_beside("UPDATE products SET id = 7 WHERE id = 1", "COMMIT");

    // Assert
    assert_eq!(
        (bump, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), int(7)]])
    );
}

#[test]
fn should_keep_both_changes_of_one_child_that_two_parents_cascade_to() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE warehouses (id INT PRIMARY KEY)",
        "CREATE TABLE order_lines (order_id INT, line_no INT, product_id INT, warehouse_id INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (product_id) REFERENCES products (id) ON DELETE SET NULL, \
         FOREIGN KEY (warehouse_id) REFERENCES warehouses (id) ON DELETE SET NULL)",
        SEED_PRODUCTS,
        "INSERT INTO warehouses VALUES (1)",
        "INSERT INTO order_lines VALUES (1, 1, 1, 1)",
    ]);
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, DELETE_PRODUCT);

    // Act
    let delete = tables.beside(
        &tables.first,
        &tables.second,
        "DELETE FROM warehouses WHERE id = 1",
        "COMMIT",
    );

    // Assert
    assert_eq!(
        (
            delete,
            tables.rows("SELECT product_id, warehouse_id FROM order_lines")
        ),
        ((true, Ok(())), vec![vec![Value::Null, Value::Null]])
    );
}

#[test]
fn should_wait_for_an_open_child_update_before_a_parent_delete() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);

    // Act
    let delete = tables.beside(&tables.first, &tables.second, DELETE_PRODUCT, "COMMIT");

    // Assert
    assert_eq!(
        (delete, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), Value::Null]])
    );
}

#[test]
fn should_wait_for_an_open_child_update_before_a_cascade_in_a_transaction() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);
    tables.run(&tables.second, "BEGIN");

    // Act
    let delete = tables.beside(&tables.first, &tables.second, DELETE_PRODUCT, "COMMIT");
    tables.run(&tables.second, "COMMIT");

    // Assert
    assert_eq!(
        (delete, tables.rows(LINES)),
        ((true, Ok(())), vec![vec![int(5), Value::Null]])
    );
}

#[test]
fn should_wait_for_an_open_child_update_before_a_cascading_upsert() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, product_code INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (product_code) REFERENCES products (code) ON UPDATE CASCADE)",
        SEED_PRODUCTS,
        "INSERT INTO order_lines VALUES (1, 1, 1, 100)",
    ]);
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);

    // Act
    let upsert = tables.beside(
        &tables.first,
        &tables.second,
        "INSERT INTO products VALUES (1, 100) ON CONFLICT (id) DO UPDATE SET code = 101",
        "COMMIT",
    );

    // Assert
    assert_eq!(
        (
            upsert,
            tables.rows("SELECT qty, product_code FROM order_lines")
        ),
        ((true, Ok(())), vec![vec![int(5), int(101)]])
    );
}

#[test]
fn should_fail_a_repeatable_read_cascade_that_waited_for_a_child_update() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);
    tables.run(&tables.second, "BEGIN ISOLATION LEVEL REPEATABLE READ");
    tables.run(&tables.second, "SELECT id FROM products");

    // Act
    let (waited, delete) = tables.beside(&tables.first, &tables.second, DELETE_PRODUCT, "COMMIT");
    let serialization = delete.map_err(|error| error.contains("could not serialize access"));

    // Assert
    assert_eq!((waited, serialization), (true, Err(true)));
}

#[test]
fn should_fail_the_commit_of_a_repeatable_read_upsert_that_waited_for_a_child_update() {
    // Arrange
    let tables = Tables::new(&[
        PRODUCTS,
        "CREATE TABLE order_lines (order_id INT, line_no INT, qty INT, product_code INT, \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (product_code) REFERENCES products (code) ON UPDATE CASCADE)",
        SEED_PRODUCTS,
        "INSERT INTO order_lines VALUES (1, 1, 1, 100)",
    ]);
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);
    tables.run(&tables.second, "BEGIN ISOLATION LEVEL REPEATABLE READ");

    // Act
    let (waited, upsert) = tables.beside(
        &tables.first,
        &tables.second,
        "INSERT INTO products VALUES (1, 100) ON CONFLICT (id) DO UPDATE SET code = 101",
        "COMMIT",
    );
    let commit = tables
        .outcome(&tables.second, "COMMIT")
        .map_err(|error| error.contains("could not serialize access"));

    // Assert
    assert_eq!((waited, upsert, commit), (true, Ok(()), Err(true)));
}

#[test]
fn should_report_a_deadlock_to_the_child_owner_that_then_wants_the_parent() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);
    tables.run(&tables.second, "BEGIN");

    // Act
    let (parent, delete) = std::thread::scope(|scope| {
        let delete = tables.start(scope, &tables.second, DELETE_PRODUCT);
        let parent = tables.start(
            scope,
            &tables.first,
            "UPDATE products SET code = 101 WHERE id = 1",
        );
        // Whichever session does not wait ends its transaction first.
        if parent.is_finished() {
            let parent = parent.join().expect("parent update");
            tables.run(&tables.first, "ROLLBACK");
            let delete = delete.join().expect("delete");
            tables.run(&tables.second, "ROLLBACK");
            (parent, delete)
        } else {
            let delete = delete.join().expect("delete");
            tables.run(&tables.second, "ROLLBACK");
            (parent.join().expect("parent update"), delete)
        }
    });

    // Assert
    assert_eq!(
        (parent.map_err(|error| error.contains("deadlock")), delete),
        (Err(true), Ok(()))
    );
}

#[test]
fn should_report_a_deadlock_to_a_cascade_that_closes_the_cycle() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, "UPDATE products SET code = 101 WHERE id = 1");
    tables.run(&tables.second, "BEGIN");
    tables.run(&tables.second, BUMP);

    // Act
    let (parent, delete) = std::thread::scope(|scope| {
        let parent = tables.start(
            scope,
            &tables.second,
            "UPDATE products SET code = 102 WHERE id = 1",
        );
        let delete = tables.start(scope, &tables.first, DELETE_PRODUCT);
        let delete = delete.join().expect("delete");
        tables.run(&tables.first, "ROLLBACK");
        let parent = parent.join().expect("parent update");
        tables.run(&tables.second, "ROLLBACK");
        (parent, delete)
    });

    // Assert
    assert_eq!(
        (parent, delete.map_err(|error| error.contains("deadlock"))),
        (Ok(()), Err(true))
    );
}

#[test]
fn should_report_a_deadlock_with_an_autocommit_update_that_cascades() {
    // Arrange
    let tables = Tables::order_lines("ON UPDATE CASCADE");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, BUMP);

    // Act
    let (parent, cascade) = std::thread::scope(|scope| {
        let cascade = tables.start(
            scope,
            &tables.second,
            "UPDATE products SET id = 7 WHERE id = 1",
        );
        let parent = tables.start(
            scope,
            &tables.first,
            "UPDATE products SET code = 101 WHERE id = 1",
        );
        let parent = parent.join().expect("parent update");
        tables.run(&tables.first, "ROLLBACK");
        (parent, cascade.join().expect("cascading update"))
    });

    // Assert
    assert_eq!(
        (
            parent.map_err(|error| error.contains("deadlock")),
            cascade,
            tables.rows(LINES)
        ),
        (Err(true), Ok(()), vec![vec![int(1), int(7)]])
    );
}

#[test]
fn should_release_the_child_claims_taken_after_a_savepoint() {
    // Arrange
    let tables = Tables::order_lines("ON DELETE SET NULL");
    tables.run(&tables.first, "INSERT INTO order_lines VALUES (1, 2, 1, 2)");
    tables.run(&tables.first, "BEGIN");
    tables.run(&tables.first, DELETE_PRODUCT);
    tables.run(&tables.first, "SAVEPOINT later");
    tables.run(&tables.first, "DELETE FROM products WHERE id = 2");
    tables.run(&tables.first, "ROLLBACK TO SAVEPOINT later");

    // Act
    let (released, held) = std::thread::scope(|scope| {
        let released = tables.start(
            scope,
            &tables.second,
            "UPDATE order_lines SET qty = 6 WHERE order_id = 1 AND line_no = 2",
        );
        let released_at_once = released.is_finished();
        if !released_at_once {
            tables.run(&tables.first, "ROLLBACK");
        }
        released
            .join()
            .expect("released row")
            .expect("released row");
        let held = tables.start(scope, &tables.second, BUMP);
        let held_waits = !held.is_finished();
        tables.run(&tables.first, "COMMIT");
        held.join().expect("held row").expect("held row");
        (released_at_once, held_waits)
    });

    // Assert
    assert_eq!(
        (released, held, tables.rows(LINES)),
        (
            true,
            true,
            vec![vec![int(5), Value::Null], vec![int(6), int(2)]]
        )
    );
}
