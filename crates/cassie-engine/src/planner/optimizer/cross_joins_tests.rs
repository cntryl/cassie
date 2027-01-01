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
    bind_equalities(&mut plan, &|_, _| false);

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
    bind_equalities(&mut plan, &|_, _| false);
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
        ["a c b", "a b c", "a b c", "a c g", "a b g c", "a b c"]
    );
}

/// The joins of a comma-separated query over `a (a1)`, `b (b1)`, `c (c1)` and
/// `d (d1)`, with `=` where an equality joins the two sides.
fn joined_tree(sql: &str) -> String {
    fn tree(source: &QuerySource) -> String {
        match source {
            QuerySource::Join {
                left, right, kind, ..
            } => {
                let operator = if *kind == JoinKind::Inner { "=" } else { "x" };
                format!("({} {operator} {})", tree(left), tree(right))
            }
            QuerySource::Collection(name) => name.to_string(),
            _ => "?".to_owned(),
        }
    }
    let mut plan = logical_plan(sql);
    let has_column = |relation: &str, column: &str| column == format!("{relation}1");
    for _ in 0..2 {
        bind_equalities(&mut plan, &has_column);
    }
    tree(&plan.source)
}

/// Refs #2762
#[test]
fn should_join_relations_by_bare_column_names_before_products() {
    // Arrange
    let statements = [
        "SELECT a1 FROM a, b WHERE a1 = b1",
        "SELECT a1 FROM a, b, c WHERE b1 = c1",
        "SELECT a1 FROM a, b, c, d WHERE a1 = c1 AND b1 = d.d1",
        // Every branch has the equality, or only some of them do.
        "SELECT a1 FROM a, b WHERE (a1 = b1 AND a2 > 1) OR (a2 < 0 AND a1 = b1) OR (a1 = b1)",
        "SELECT a1 FROM a, b WHERE (a1 = b1 AND a2 > 1) OR a2 < 0",
        // Nothing tells whose column this is.
        "SELECT a1 FROM a, b WHERE a1 = other",
    ];

    // Act
    let trees = statements.map(joined_tree);

    // Assert
    assert_eq!(
        trees,
        [
            "(a = b)",
            "(a x (b = c))",
            "((a = c) x (b = d))",
            "(a = b)",
            "(a x b)",
            "(a x b)"
        ]
    );
}

/// Refs #2474
#[test]
fn should_connect_relations_when_a_join_has_copies_of_other_conditions() {
    // Arrange
    let mut plan = logical_plan(
        "SELECT a.id FROM a, b, c WHERE a.id = c.a AND b.id = c.b AND b.n = c.list[1]",
    );
    let QuerySource::Join { kind, on, .. } = &mut plan.source else {
        panic!("a join");
    };
    *kind = JoinKind::Inner;
    *on = plan.filter.clone().expect("WHERE filter");

    // Act
    bind_equalities(&mut plan, &|_, _| false);

    // Assert
    let QuerySource::Join { left, kind, .. } = &plan.source else {
        panic!("a join");
    };
    assert_eq!(*kind, JoinKind::Inner);
    assert!(
        matches!(
            &**left,
            QuerySource::Join {
                kind: JoinKind::Inner,
                ..
            }
        ),
        "{left:?}"
    );
}
