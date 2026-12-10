//! Prove a selective owner prefix from the bound two-table statement.

use std::num::NonZeroUsize;

use crate::catalog::{self, CollectionStorageMode, IndexKind, IndexMeta};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{BinaryOp, Expr, JoinKind, QuerySource, SelectItem, SortDirection};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;

use super::SourceExecutionEnv;

pub(super) struct Shape<'a> {
    pub(super) parent: Side<'a>,
    pub(super) child: Side<'a>,
    pub(super) parent_key: &'a str,
    pub(super) child_key: &'a str,
    pub(super) order_key: &'a str,
    pub(super) value: i32,
    pub(super) limit: NonZeroUsize,
}

pub(super) struct Side<'a> {
    pub(super) name: &'a str,
    pub(super) qualifier: String,
}

pub(super) struct ExactIndex {
    pub(super) index: IndexMeta,
    pub(super) relation_id: u64,
}

impl<'a> Shape<'a> {
    pub(super) fn select(plan: &'a LogicalPlan, result_cap: usize) -> Option<Self> {
        let QuerySource::Join {
            left,
            right,
            kind: JoinKind::Inner,
            on,
            ..
        } = &plan.source
        else {
            return None;
        };
        if plan.distinct
            || !plan.distinct_on.is_empty()
            || !plan.group_by.is_empty()
            || plan.grouping_subtotal
            || plan.having.is_some()
            || plan.set.is_some()
            || !plan.ctes.is_empty()
            || plan.offset.is_some()
        {
            return None;
        }
        let Some(Expr::IntegerLiteral(limit)) = plan.limit else {
            return None;
        };
        let limit = NonZeroUsize::new(usize::try_from(limit).ok()?)?;
        if limit.get() > result_cap {
            return None;
        }
        let parent = Side::select(left)?;
        let child = Side::select(right)?;
        if parent.name == child.name || parent.qualifier == child.qualifier {
            return None;
        }
        if !plan.projection.iter().all(|item| match item {
            SelectItem::Column { name, alias }
            | SelectItem::Expr {
                expr: Expr::Column(name),
                alias,
            } => parent
                .column_name(name)
                .or_else(|| child.column_name(name))
                .is_some_and(|field| alias.as_deref().is_none_or(|alias| alias == field)),
            _ => false,
        }) {
            return None;
        }
        let [order] = plan.order.as_slice() else {
            return None;
        };
        let Expr::Column(order_key) = &order.expr else {
            return None;
        };
        if !matches!(order.direction, SortDirection::Asc) || order.nulls.is_some() {
            return None;
        }
        let order_key = child.column_name(order_key)?;
        let (comparison_left, comparison_right) = equality(on)?;
        let (parent_key, child_key) =
            bind_join_keys(&parent, &child, comparison_left, comparison_right)
                .or_else(|| bind_join_keys(&parent, &child, comparison_right, comparison_left))?;
        let (left, right) = equality(plan.filter.as_ref()?)?;
        let value = parent_value(&parent, parent_key, left, right)
            .or_else(|| parent_value(&parent, parent_key, right, left))?;
        Some(Self {
            parent,
            child,
            parent_key,
            child_key,
            order_key,
            value,
            limit,
        })
    }

    pub(super) fn indexes(&self, env: &SourceExecutionEnv<'_>) -> Option<(ExactIndex, ExactIndex)> {
        let catalog = &env.cassie.catalog;
        if !self
            .parent
            .direct_field(catalog, self.parent_key, &DataType::Int)
            || !self
                .child
                .direct_field(catalog, self.child_key, &DataType::Int)
            || !self
                .child
                .direct_field(catalog, self.order_key, &DataType::Text)
        {
            return None;
        }
        let parent_pk = single_primary_key(catalog, self.parent.name, self.parent_key)?;
        single_primary_key(catalog, self.child.name, self.order_key)?;
        let owner = catalog.get_constraint(self.child.name, self.child_key)?;
        if !owner.not_null && !owner.primary_key {
            return None;
        }
        let parent = self.parent.index(catalog, &[self.parent_key], |index| {
            index.unique && catalog::local_name(&index.name) == parent_pk
        })?;
        let child = self
            .child
            .index(catalog, &[self.child_key, self.order_key], |_| true)?;
        Some((parent, child))
    }
}

impl<'a> Side<'a> {
    fn select(source: &'a QuerySource) -> Option<Self> {
        let QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } = source
        else {
            return None;
        };
        let QuerySource::Collection(name) = source.as_ref() else {
            return None;
        };
        column_aliases.is_empty().then(|| Self {
            name,
            qualifier: crate::sql::binder::alias_row_qualifier(alias),
        })
    }

    fn column_name<'b>(&self, reference: &'b str) -> Option<&'b str> {
        let path = ColumnIdentifierPath::parse(reference).ok()?;
        let (qualifier, field) = reference.split_once('.')?;
        // The binder's opaque alias carrier and unquoted direct field are the
        // exact shape of this route. Other identifier forms use the normal join.
        (qualifier == self.qualifier
            && path.namespace_qualifier().as_deref() == Some(qualifier)
            && path.field_lookup_key() == field
            && path.final_name() == field
            && field
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
        .then_some(field)
    }

    fn direct_field(&self, catalog: &catalog::Catalog, name: &str, kind: &DataType) -> bool {
        catalog
            .inspect_collection_schema(self.name, |schema| {
                schema
                    .field(name)
                    .is_some_and(|field| field.domain.is_none() && &field.data_type == kind)
            })
            .unwrap_or(false)
    }

    fn index(
        &self,
        catalog: &catalog::Catalog,
        fields: &[&str],
        matches: impl Fn(&IndexMeta) -> bool,
    ) -> Option<ExactIndex> {
        if catalog.collection_storage_mode(self.name) != Some(CollectionStorageMode::RowStore) {
            return None;
        }
        let relation_id = catalog
            .collection_storage_id(self.name)
            .filter(|id| *id != 0)?;
        let index = catalog.list_indexes(self.name).into_iter().find(|index| {
            index.kind == IndexKind::Scalar
                && index.collection == self.name
                && index.predicate.is_none()
                && index.expressions.is_empty()
                && index.include_fields.is_empty()
                && index.jsonb_key_version().is_none()
                && index.access_method() == "btree"
                && fields.iter().enumerate().all(|(key, _)| {
                    index.key_option(key, "collation").is_none()
                        && index.key_option(key, "operator_class").is_none()
                })
                && index.catalog_oid().is_some_and(|oid| oid != 0)
                && index.storage_id().is_none_or(|id| id != 0)
                && index.relation_id().is_none_or(|id| id == relation_id)
                && index
                    .normalized_fields()
                    .iter()
                    .map(String::as_str)
                    .eq(fields.iter().copied())
                && matches(index)
        })?;
        Some(ExactIndex { index, relation_id })
    }
}

fn bind_join_keys<'a>(
    parent: &Side<'_>,
    child: &Side<'_>,
    left: &'a Expr,
    right: &'a Expr,
) -> Option<(&'a str, &'a str)> {
    let (Expr::Column(left), Expr::Column(right)) = (left, right) else {
        return None;
    };
    Some((parent.column_name(left)?, child.column_name(right)?))
}

fn parent_value(parent: &Side<'_>, key: &str, left: &Expr, right: &Expr) -> Option<i32> {
    let (Expr::Column(column), Expr::IntegerLiteral(value)) = (left, right) else {
        return None;
    };
    if parent.column_name(column)? != key {
        return None;
    }
    i32::try_from(*value).ok()
}

fn equality(expr: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return None;
    };
    Some((left, right))
}

fn single_primary_key(catalog: &catalog::Catalog, collection: &str, field: &str) -> Option<String> {
    let constraints = catalog.get_constraints(collection);
    let mut primary_keys = constraints
        .iter()
        .filter(|constraint| constraint.primary_key);
    let key = primary_keys.next()?;
    if key.field != field
        || primary_keys.next().is_some()
        || catalog::is_composite_primary_key_member(key, &constraints)
    {
        return None;
    }
    Some(
        key.primary_key_name
            .clone()
            .unwrap_or_else(|| format!("{}_pkey", catalog::local_name(collection))),
    )
}
