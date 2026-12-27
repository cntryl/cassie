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

/// The relations in the order in which the plan joins them.
fn joined_order(sql: &str) -> Vec<String> {
    fn collect(source: &QuerySource, names: &mut Vec<String>) {
        match source {
            QuerySource::Join { left, right, .. } => {
                collect(left, names);
                collect(right, names);
            }
            QuerySource::Aliased { alias, .. } => names.push(alias.clone()),
            QuerySource::Collection(name) => names.push(name.to_string()),
            _ => names.push("?".to_owned()),
        }
    }
    let mut plan = logical_plan(sql);
    bind_equalities(&mut plan);
    let mut names = Vec::new();
    collect(&plan.source, &mut names);
    names
}

#[test]
fn should_join_a_comma_separated_relation_after_one_that_it_is_connected_to() {
    // Arrange
    let statements = [
        "SELECT a.id FROM a, b, c WHERE a.id = c.a AND b.id = c.b",
        // No order avoids a product here.
        "SELECT a.id FROM a, b, c WHERE a.id = b.id",
        // `*` keeps the columns in their written order.
        "SELECT * FROM a, b, c WHERE a.id = c.a AND b.id = c.b",
        "SELECT a.id FROM a, generate_series(1, 3) g, c WHERE a.id = c.a",
        "SELECT a.id FROM a, b, generate_series(1, a.n) g, c WHERE a.id = c.a AND b.id = c.b",
        "SELECT a.id FROM a LEFT JOIN b ON true, c WHERE a.id = c.a",
    ];

    // Act
    let orders = statements.map(|sql| joined_order(sql).join(" "));

    // Assert
    assert_eq!(
        orders,
        ["a c b", "a b c", "a b c", "a g c", "a b g c", "a b c"]
    );
}
