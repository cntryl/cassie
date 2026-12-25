//! Constants that the query of a write reads as `text` (#2302, #2364).
//!
//! `PostgreSQL` leaves a quoted constant or a `NULL` in the list of an inserted
//! query without a type, so that it takes the type of its column. It is `text`
//! once the query compares it: in a set operation, unless another query of that
//! operation gives the type, with `DISTINCT`, and where `DISTINCT ON`, `ORDER BY`
//! or `GROUP BY` names the output.

use super::super::order_positions::{alias_of, is_star};
use super::columns::Sources;
use crate::sql::ast::{Expr, OrderPosition, SelectItem, SelectStatement};
use crate::sql::ColumnIdentifierPath;

/// An output of one query, as far as its list tells.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    /// Something other than a constant without a type.
    Typed,
    /// A constant that nothing gives a type.
    Untyped,
    /// A constant that a clause of the query makes `text`.
    Text,
}

impl Output {
    /// The output of a set operation with `other` in the same place.
    fn combined(self, other: Self) -> Self {
        match (self, other) {
            (Self::Text, _) | (_, Self::Text) => Self::Text,
            (Self::Untyped, Self::Untyped) => Self::Untyped,
            _ => Self::Typed,
        }
    }
}

impl Sources<'_> {
    /// Whether each output of `select`, which is not bound yet, is a constant
    /// that the query reads as `text`. It is empty when `select` lists none.
    /// A query that is a `subquery` gives none of its constants another type.
    pub(super) fn text_constants(&self, select: &SelectStatement, subquery: bool) -> Vec<bool> {
        if !select.projection.iter().any(is_untyped_constant) {
            return Vec::new();
        }
        let mut outputs = self.constants(select);
        let mut set = select.set.as_deref();
        while let Some(operation) = set {
            let right = self.within(select, |sources| sources.constants(&operation.right));
            for (output, right) in outputs.iter_mut().zip(right) {
                *output = output.combined(right);
            }
            set = operation.right.set.as_deref();
        }
        let compared = subquery || select.set.is_some();
        outputs
            .into_iter()
            .map(|output| match output {
                Output::Typed => false,
                Output::Untyped => compared,
                Output::Text => true,
            })
            .collect()
    }

    /// The outputs of `select` without its set operation.
    fn constants(&self, select: &SelectStatement) -> Vec<Output> {
        let mut outputs = Vec::with_capacity(select.projection.len());
        for item in &select.projection {
            if is_star(item) {
                let columns = outputs.len() + self.star_width(select, item);
                outputs.resize(columns, Output::Typed);
            } else if !is_untyped_constant(item) {
                outputs.push(Output::Typed);
            } else if self.is_compared(select, outputs.len(), alias_of(item)) {
                outputs.push(Output::Text);
            } else {
                outputs.push(Output::Untyped);
            }
        }
        outputs
    }

    /// How many columns the `*` that is `item` stands for.
    fn star_width(&self, select: &SelectStatement, item: &SelectItem) -> usize {
        let starred = SelectStatement {
            projection: vec![item.clone()],
            set: None,
            ..select.clone()
        };
        self.output(&starred, false).0.len()
    }

    /// Whether a clause of `select` compares the output at `index`, a constant
    /// that is called `alias`.
    fn is_compared(&self, select: &SelectStatement, index: usize, alias: Option<&str>) -> bool {
        let is_position = |key: &Expr| {
            matches!(key, Expr::IntegerLiteral(position)
                if OrderPosition::Written(*position).index() == Some(index))
        };
        let is_alias = |key: &Expr| match (key, alias) {
            (Expr::Column(name), Some(alias)) => names(name, alias),
            _ => false,
        };
        // The keys of a set operation order its result.
        let ordered = select.set.is_none()
            && select.order.iter().any(|key| match key.position {
                Some(position) => position.index() == Some(index),
                None => is_alias(&key.expr),
            });
        ordered
            || select.distinct
            || select
                .distinct_on
                .iter()
                .any(|key| is_position(key) || is_alias(key))
            // `GROUP BY` takes a name for a column of the source first.
            || select.group_by.iter().any(|key| {
                is_position(key) || is_alias(key) && !self.reads_source_column(select, key)
            })
    }

    fn reads_source_column(&self, select: &SelectStatement, key: &Expr) -> bool {
        let Expr::Column(name) = key else {
            return false;
        };
        self.selected(select)
            .iter()
            .flat_map(|relation| &relation.columns)
            .any(|column| column.is_named(name))
    }
}

/// Whether `item` lists a quoted constant or a `NULL`.
fn is_untyped_constant(item: &SelectItem) -> bool {
    matches!(
        item,
        SelectItem::Expr {
            expr: Expr::StringLiteral(_) | Expr::Null,
            ..
        }
    )
}

/// Whether the reference `name` is the output alias `alias`.
fn names(name: &str, alias: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
        && ColumnIdentifierPath::reference_field_key(name)
            == ColumnIdentifierPath::stored_field_key(alias)
}
