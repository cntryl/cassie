//! Spell out `*` while the relations are still in `FROM` order.
//!
//! The optimizer may run the joins of a `FROM` clause in another order, and a
//! joined row holds its relations in the order they were joined.

use super::{Catalog, CteScope, SelectItem, SelectStatement};
use cassie_runtime::CassieError;

/// Expands `*` over a join that the optimizer may reorder. Every other item
/// and clause keeps its written form, and so does every other source.
pub(super) fn expand(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    let is_star = |item: &SelectItem| matches!(item, SelectItem::Wildcard);
    // A grouped query rejects `*` itself.
    if !select.group_by.is_empty()
        || !select.projection.iter().any(is_star)
        || !cassie_planner::optimizer::join_order_may_change(&select.source)
    {
        return Ok(());
    }
    let mut spaces = Vec::new();
    super::namespaces(&select.source, catalog, scope, &mut spaces)?;
    let has_declared_id = super::declares_id(&spaces);
    let mut projection = Vec::new();
    for item in std::mem::take(&mut select.projection) {
        if is_star(&item) {
            super::expand_wildcard(&mut projection, &spaces, false, has_declared_id);
        } else {
            projection.push(item);
        }
    }
    select.projection = projection;
    Ok(())
}
