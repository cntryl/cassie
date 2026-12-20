use super::bind_equalities;
use crate::planner::logical::{self, LogicalPlan};
use crate::sql::ast::{BinaryOp, Expr, JoinKind, QuerySource};
use crate::sql::binder::BoundStatement;

fn logical_plan(sql: &str) -> LogicalPlan {
    logical::plan(&BoundStatement {
        statement: crate::sql::parse_statement(sql).expect("cross-join SQL"),
        indexes: Vec::new(),
    })
    .expect("logical plan")
}

fn equality(left: &str, right: &str) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column(left.to_owned())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Column(right.to_owned())),
    }
}

#[test]
fn should_keep_bound_cross_join_equalities_in_the_residual_filter() {
    // Arrange
    let mut plan =
        logical_plan("SELECT a.id FROM a CROSS JOIN b CROSS JOIN c WHERE a.id=b.id AND a.id=c.id");
    let expected_filter = plan.filter.as_ref().expect("WHERE filter").clone();

    // Act
    bind_equalities(&mut plan);

    // Assert
    let QuerySource::Join {
        left,
        kind: JoinKind::Inner,
        on: outer_on,
        ..
    } = &plan.source
    else {
        panic!("outer crossing equality was bound")
    };
    let QuerySource::Join {
        kind: JoinKind::Inner,
        on: inner_on,
        ..
    } = left.as_ref()
    else {
        panic!("inner crossing equality was bound")
    };
    assert!(inner_on.structurally_eq(&equality("a.id", "b.id")));
    assert!(outer_on.structurally_eq(&equality("a.id", "c.id")));
    assert!(plan
        .filter
        .as_ref()
        .expect("residual WHERE filter")
        .structurally_eq(&expected_filter));
}
