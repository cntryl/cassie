//! Selects the resolved base-heap reads that retain typed decode refusals.

use crate::catalog::{Catalog, CollectionStorageMode};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{QuerySource, SelectItem};

pub(super) fn reads_direct_heap(catalog: &Catalog, plan: &LogicalPlan) -> bool {
    let QuerySource::Collection(collection) = &plan.source else {
        return false;
    };
    plan.command.is_none()
        && plan.ctes.is_empty()
        && plan.set.is_none()
        && plan.filter.is_none()
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.order.is_empty()
        && plan.limit.is_none()
        && plan.offset.is_none()
        && plan.group_by.is_empty()
        && plan.having.is_none()
        && plan
            .projection
            .iter()
            .all(|item| matches!(item, SelectItem::Wildcard | SelectItem::Column { .. }))
        && catalog.get_collection(collection).is_some_and(|table| {
            table.storage_id != 0 && table.storage_mode == CollectionStorageMode::RowStore
        })
}
