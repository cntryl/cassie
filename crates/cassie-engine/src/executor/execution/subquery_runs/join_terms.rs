//! The conditions of the joins in a subquery.

use super::super::Expr;
use super::names::is_column_of;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::{BinaryOp, JoinKind, QuerySource, SelectStatement};

/// `select` with the conditions of its inner joins that read a row around it
/// in `WHERE`, where they mean the same and can choose the rows of a table.
/// `None` when there is none.
///
/// A join sees fewer relations than `WHERE`, so only names that mean the same
/// in both places are moved.
pub(super) fn with_outer_terms_in_filter(select: &SelectStatement) -> Option<SelectStatement> {
    let mut moved = select.clone();
    let mut terms = Vec::new();
    take_outer_terms(&mut moved.source, &select.source, &mut terms);
    if terms.is_empty() {
        return None;
    }
    moved.filter = moved.filter.take().into_iter().chain(terms).reduce(and);
    Some(moved)
}

/// `source` with joins that keep their relations and merged columns only.
pub(super) fn without_conditions(source: &mut QuerySource) {
    if let QuerySource::Join {
        left,
        right,
        on,
        using,
        ..
    } = source
    {
        if using.is_empty() {
            *on = Expr::BoolLiteral(true);
        }
        without_conditions(left);
        without_conditions(right);
    }
}

fn take_outer_terms(source: &mut QuerySource, all: &QuerySource, terms: &mut Vec<Expr>) {
    let (taken, kept) = {
        let QuerySource::Join {
            kind: JoinKind::Inner | JoinKind::Cross,
            on,
            ..
        } = &*source
        else {
            return;
        };
        let mut found = Vec::new();
        conjuncts(on, &mut found);
        found
            .into_iter()
            .cloned()
            .partition::<Vec<_>, _>(|term| reads_outer_row(term, source, all))
    };
    let QuerySource::Join {
        left, right, on, ..
    } = source
    else {
        return;
    };
    if !taken.is_empty() {
        *on = kept
            .into_iter()
            .reduce(and)
            .unwrap_or(Expr::BoolLiteral(true));
        terms.extend(taken);
    }
    take_outer_terms(left, all, terms);
    take_outer_terms(right, all, terms);
}

/// Whether `term` reads a row around the query, and only names that no other
/// relation of the query can take.
fn reads_outer_row(term: &Expr, join: &QuerySource, all: &QuerySource) -> bool {
    let mut outer = false;
    let unclear = term.any_descendant_or_self(&mut |node| match node {
        Expr::Column(name) if is_column_of(join, name) => false,
        Expr::Column(name) if is_qualified(name) && !is_column_of(all, name) => {
            outer = true;
            false
        }
        Expr::Column(_) => true,
        _ => node.subquery_statement().is_some(),
    });
    outer && !unclear
}

fn is_qualified(name: &str) -> bool {
    crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|path| path.is_qualified())
}

fn and(left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::And,
        right: Box::new(right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::ast::QueryStatement;

    fn select(sql: &str) -> SelectStatement {
        match crate::sql::parser::parse_statement(sql)
            .expect("parse")
            .statement
        {
            QueryStatement::Select(select) => *select,
            _ => panic!("a query"),
        }
    }

    /// Refs #2986.
    #[test]
    fn should_move_a_condition_on_the_outer_row_out_of_an_inner_join() {
        // Arrange
        let written =
            select("SELECT 1 FROM p JOIN b ON b.id = o.id AND b.part = p.part WHERE p.id = o.id");
        let expected =
            select("SELECT 1 FROM p JOIN b ON b.part = p.part WHERE p.id = o.id AND b.id = o.id");

        // Act
        let moved = with_outer_terms_in_filter(&written).expect("a condition to move");

        // Assert
        assert_eq!(
            format!("{:?}", moved.source),
            format!("{:?}", expected.source)
        ); // `==` does not compare joins.
        assert!(moved
            .filter
            .expect("a filter")
            .structurally_eq(&expected.filter.expect("a filter")));
    }

    /// Refs #2986.
    #[test]
    fn should_leave_a_condition_that_could_change_its_meaning() {
        // Arrange
        let kept = [
            "SELECT 1 FROM p LEFT JOIN b ON b.id = o.id",
            "SELECT 1 FROM p FULL JOIN b ON b.id = o.id",
            "SELECT 1 FROM (p JOIN b ON b.id = o.id) RIGHT JOIN c ON c.id = p.id",
            "SELECT 1 FROM p JOIN b ON b.id = outer_id",
            "SELECT 1 FROM p JOIN b ON b.id = o.id JOIN o ON o.id = p.id",
            "SELECT 1 FROM p JOIN b ON b.id = p.id",
            "SELECT 1 FROM p JOIN b ON b.id = (SELECT max(o.id) FROM c)",
        ];

        // Act
        let moved = kept.map(|sql| with_outer_terms_in_filter(&select(sql)).is_some());

        // Assert
        assert_eq!(moved, [false; 7]);
    }
}
