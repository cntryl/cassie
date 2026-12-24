//! The `WITH` queries in scope where a nested query starts.

use super::{Fold, Node};
use crate::sql::ast::{CommonTableExpression, CteQuery, SelectStatement};
use std::borrow::Cow;

impl<'a> Fold<'a, '_> {
    /// The list of `select` after the lists of the queries around it, so that
    /// an inner name hides an outer one. Only parameters need the outer lists.
    pub(super) fn with_queries(
        &self,
        select: &'a SelectStatement,
    ) -> Cow<'a, [CommonTableExpression]> {
        let own = Cow::Borrowed(select.ctes.as_slice());
        if self.occurrences.slots.values.is_empty() {
            return own;
        }
        let mut visible = Vec::new();
        for (index, frame) in self.frames.values.iter().enumerate() {
            let Node::Select(outer) = frame.node else {
                continue;
            };
            visible.extend_from_slice(&outer.ctes[..self.completed(index, outer)]);
        }
        if visible.is_empty() {
            return own;
        }
        visible.extend_from_slice(&select.ctes);
        Cow::Owned(visible)
    }

    /// How many `WITH` queries of the select at `index` the current place can
    /// read. A body reads those before it, and a recursive term also its own.
    fn completed(&self, index: usize, outer: &SelectStatement) -> usize {
        let Some(list) = self.frames.values.get(index + 1) else {
            return outer.ctes.len();
        };
        if !matches!(list.node, Node::Ctes(_)) {
            return outer.ctes.len();
        }
        // `next` already counts the child that is being read.
        let current = list.next.saturating_sub(1);
        let recursive = self.frames.values.get(index + 2).is_some_and(|body| {
            matches!(body.node, Node::Cte(CteQuery::Recursive { .. })) && body.next == 2
        });
        (current + usize::from(recursive)).min(outer.ctes.len())
    }
}
