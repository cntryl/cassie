//! The columns that the query of a derived table declares, where a `*` stands
//! for the columns of its relations.

use super::super::{QuerySource, SelectItem};
use crate::sql::ast::SelectStatement;
use crate::sql::ColumnIdentifierPath;

/// Whether `select` returns a column `name`. `relation_declares` says whether
/// its `FROM` has one.
pub(super) fn declares(
    select: &SelectStatement,
    name: &str,
    relation_declares: impl Fn(&QuerySource) -> bool,
) -> bool {
    // `relation.*` stands for every column only when there is one relation.
    let single = !matches!(select.source, QuerySource::Join { .. });
    let stands_for_all = |item: &SelectItem| match item {
        SelectItem::Wildcard => true,
        SelectItem::Column { name: written, .. } => {
            single && ColumnIdentifierPath::is_qualified_wildcard(written)
        }
        _ => false,
    };
    select.projection.iter().any(|item| {
        if stands_for_all(item) {
            relation_declares(&select.source)
        } else {
            item.output_name().eq_ignore_ascii_case(name)
        }
    })
}
