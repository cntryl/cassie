use super::{used, Controls, SelectParts};
use cassie_sql::ast::QueryStatement;

struct Unlimited;

impl Controls for Unlimited {
    type Error = ();
    type Reservation = ();

    fn check_interruption(&self) -> Result<(), ()> {
        Ok(())
    }
    fn reserve_query_memory(&self, _: usize) -> Result<(), ()> {
        Ok(())
    }
    fn depth_error() {}
}

#[test]
fn should_preserve_transitive_ctes_and_exclude_unused_siblings() {
    // Arrange
    let sql = "WITH a AS (SELECT 1 AS n), b AS (SELECT n FROM a), c AS (SELECT 2) SELECT n FROM b";
    let parsed = cassie_sql::parse_statement(sql).expect("parse");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT")
    };

    // Act
    let live = used(&SelectParts::of(&select), &Unlimited).expect("analyze");

    // Assert
    assert!(live.contains(0));
    assert!(live.contains(1));
    assert!(!live.contains(2));
}
