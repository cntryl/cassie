//! How much stack a chain of referential actions takes. A stack that overflows
//! ends the process, so these tests measure a short chain instead of
//! overflowing with a long one.

use std::cell::Cell;
use std::hint::black_box;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

thread_local! {
    /// The lowest and the highest stack address at which this thread looked
    /// for the children of a row.
    static POSITIONS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

pub(super) fn note_stack_position() {
    let marker = 0_u8;
    let position = std::ptr::from_ref(black_box(&marker)).addr();
    POSITIONS.with(|positions| {
        let (low, high) = positions.get().unwrap_or((position, position));
        positions.set(Some((low.min(position), high.max(position))));
    });
}

/// Runs `sql` on a chain of `rows` rows, in which each row refers to the one
/// before it. Returns the bytes of stack between the searches for children and
/// the number of rows that the statement leaves in tenant 1.
fn stack_of_chain(rows: usize, sql: &str) -> (usize, usize) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("owner", None);
    run(
        &cassie,
        &session,
        "CREATE TABLE chain (tenant INT, id INT, parent INT, PRIMARY KEY (tenant, id), \
         FOREIGN KEY (tenant, parent) REFERENCES chain (tenant, id) \
         ON DELETE CASCADE ON UPDATE CASCADE)",
    );
    run(
        &cassie,
        &session,
        &format!(
            "INSERT INTO chain SELECT 1, g, NULLIF(g - 1, 0) FROM generate_series(1, {rows}) AS s(g)"
        ),
    );
    POSITIONS.set(None);
    run(&cassie, &session, sql);
    let (low, high) = POSITIONS.get().expect("the statement looks for children");
    let left = cassie
        .execute_sql(
            &session,
            "SELECT id FROM chain WHERE tenant = 1",
            Vec::new(),
        )
        .expect("rows that are left")
        .rows()
        .len();
    (high - low, left)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie.execute_sql(session, sql, Vec::new()).expect(sql);
}

/// Chains of 3 and of 33 rows. One recursive call for each of the 30 more rows
/// would take far more than [`ALLOWED_DIFFERENCE`].
fn stack_of_both_chains(sql: &str) -> [(usize, usize); 2] {
    [stack_of_chain(3, sql), stack_of_chain(33, sql)]
}

const ALLOWED_DIFFERENCE: usize = 1024;

/// Refs #2879.
#[test]
fn should_delete_a_cascade_chain_without_more_stack_for_each_row() {
    // Arrange
    let sql = "DELETE FROM chain WHERE id = 1";

    // Act
    let [(short, short_left), (long, long_left)] = stack_of_both_chains(sql);

    // Assert
    assert_eq!((short_left, long_left), (0, 0));
    assert!(
        long <= short + ALLOWED_DIFFERENCE,
        "3 rows take {short} bytes of stack and 33 rows take {long}"
    );
}

/// Refs #2879.
#[test]
fn should_update_a_cascade_chain_without_more_stack_for_each_row() {
    // Arrange
    let sql = "UPDATE chain SET tenant = 2 WHERE id = 1";

    // Act
    let [(short, short_left), (long, long_left)] = stack_of_both_chains(sql);

    // Assert
    assert_eq!((short_left, long_left), (0, 0));
    assert!(
        long <= short + ALLOWED_DIFFERENCE,
        "3 rows take {short} bytes of stack and 33 rows take {long}"
    );
}
