//! The clauses of `INSERT`, `UPDATE`, `DELETE` and `MERGE`, in the order the
//! walk that counts their parameters visits them.

use super::Node;
use crate::sql::ast;

pub(super) fn insert_child(insert: &ast::InsertStatement, index: usize) -> Option<Node<'_>> {
    match index {
        0 => Some(Node::Ctes(&insert.ctes)),
        1 => Some(Node::InsertSource(&insert.source)),
        2 => Some(Node::ArrayTargets(&insert.array_targets)),
        3 => insert
            .on_conflict
            .as_ref()
            .map(|clause| Node::Conflict(&clause.action)),
        4 => insert
            .on_conflict
            .as_ref()
            .map(|clause| Node::RowSubqueries(&clause.update_row_subqueries)),
        _ => Some(Node::Items(&insert.returning)),
    }
}

pub(super) fn update_child(update: &ast::UpdateStatement, index: usize) -> Option<Node<'_>> {
    match index {
        0 => Some(Node::Ctes(&update.ctes)),
        1 => Some(Node::Assignments(&update.assignments)),
        2 => Some(Node::RowSubqueries(&update.row_subqueries)),
        3 => Some(Node::ArrayTargets(&update.array_targets)),
        4 => update.from.as_ref().map(|from| Node::Source(&from.source)),
        5 => update.filter.as_ref().map(Node::Expr),
        _ => Some(Node::Items(&update.returning)),
    }
}

pub(super) fn delete_child(delete: &ast::DeleteStatement, index: usize) -> Option<Node<'_>> {
    match index {
        0 => Some(Node::Ctes(&delete.ctes)),
        1 => delete
            .using
            .as_ref()
            .map(|using| Node::Source(&using.source)),
        2 => delete.filter.as_ref().map(Node::Expr),
        _ => Some(Node::Items(&delete.returning)),
    }
}

pub(super) fn merge_child(merge: &ast::MergeStatement, index: usize) -> Node<'_> {
    match index {
        0 => Node::Ctes(&merge.ctes),
        1 => Node::Source(&merge.source.source),
        2 => Node::Expr(&merge.on),
        3 => Node::MergeClauses(&merge.clauses),
        _ => Node::Items(&merge.returning),
    }
}

pub(super) fn merge_clause_child(clause: &ast::MergeClause, index: usize) -> Option<Node<'_>> {
    match (index, &clause.action) {
        (0, _) => clause.condition.as_ref().map(Node::Expr),
        (1, ast::MergeAction::Update { assignments, .. }) => Some(Node::Assignments(assignments)),
        (
            1,
            ast::MergeAction::Insert {
                values: Some(values),
                ..
            },
        ) => Some(Node::Expressions(values)),
        (2, ast::MergeAction::Update { row_subqueries, .. }) => {
            Some(Node::RowSubqueries(row_subqueries))
        }
        _ => None,
    }
}
