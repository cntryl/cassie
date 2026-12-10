//! Execute an inner join from a filtered left stream and a unique right key.
//!
//! A plain scalar read of an already materialized CTE can rule out every
//! left row before either join input is scanned. A matching revision still
//! drives the same snapshot-bound index reader, one qualified row at a time.

use std::borrow::Cow;

use crate::executor::execution::exists_projection;
use crate::planner::lateral_filter::conjuncts;
use crate::planner::logical::LogicalPlan;
use crate::runtime::ExplainPhase;
use crate::sql::ast::{BinaryOp, QueryStatement, SelectItem, SubqueryExpr, SubqueryKind};
use crate::types::DataType;

use super::super::Batch;
use super::super::{column_belongs_to, finish_retained_join, qualify_column_names, JoinResult};
use super::{
    check_timeout, collection_field_data_type, collection_scan_fields,
    execute_indexed_bounded_inner_join, has_session_changes, join_field_for_collection,
    merge_join_keys, usable_scalar_join_index, BatchRow, CteContext, Expr, IndexedFilter,
    IndexedJoinPlan, IndexedJoinSpec, JoinKind, JoinRetentionContext, JoinSide, QueryError,
    QuerySource, SourceExecutionEnv, Value,
};

struct Relation<'a> {
    collection: &'a str,
    qualifier: Cow<'a, str>,
    names: Vec<String>,
    fields: Vec<String>,
}

impl<'a> Relation<'a> {
    fn from_source(env: &SourceExecutionEnv<'_>, source: &'a QuerySource) -> Option<Self> {
        let (source, alias) = match source {
            QuerySource::Aliased { source, alias, .. } => (source.as_ref(), Some(alias)),
            source => (source, None),
        };
        let QuerySource::Collection(collection) = source else {
            return None;
        };
        if env.cassie.catalog.get_view(collection).is_some()
            || env
                .cassie
                .catalog
                .get_materialized_projection(collection)
                .is_some()
            || has_session_changes(env, collection)
        {
            return None;
        }
        let qualifier = alias.map_or(Cow::Borrowed(collection.as_str()), |name| {
            Cow::Owned(crate::sql::binder::alias_row_qualifier(name))
        });
        let names = collection_scan_fields(env, collection)?;
        Some(Self {
            collection,
            names: qualify_column_names(names, &qualifier),
            qualifier,
            fields: Vec::new(),
        })
    }

    fn owns(&self, other: &Relation<'_>, column: &str) -> bool {
        column_belongs_to(column, &self.names, &other.names)
    }

    fn require_field(&mut self, column: &str) -> Option<()> {
        let field = join_field_for_collection(column, &self.qualifier)?;
        if !self.fields.contains(&field) {
            self.fields.push(field);
        }
        Some(())
    }
}

struct Selected<'a> {
    left: Relation<'a>,
    right: Relation<'a>,
    predicate: &'a Expr,
    on: &'a Expr,
    empty: bool,
}

impl<'a> Selected<'a> {
    fn from_plan(
        env: &SourceExecutionEnv<'_>,
        plan: &'a LogicalPlan,
        ctes: &CteContext,
    ) -> Option<Self> {
        let predicate = plan.filter.as_ref()?;
        if ctes.is_empty()
            || !predicate.contains_subquery()
            || plan.distinct
            || !plan.distinct_on.is_empty()
            || !plan.group_by.is_empty()
            || plan.grouping_subtotal
            || plan.having.is_some()
        {
            return None;
        }
        let QuerySource::Join {
            left,
            right,
            kind: JoinKind::Inner,
            on,
            using,
        } = &plan.source
        else {
            return None;
        };
        if !using.is_empty() {
            return None;
        }
        let mut left = Relation::from_source(env, left)?;
        let mut right = Relation::from_source(env, right)?;
        let mut terms = Vec::new();
        conjuncts(predicate, &mut terms);
        let mut scalar_gate = false;
        let mut empty = false;
        for term in terms {
            let (column, operand) = left_equality(term, &left, &right)?;
            left.require_field(column)?;
            if let Expr::Subquery(subquery) = operand {
                let gate = materialized_scalar(ctes, subquery)?;
                scalar_gate = true;
                empty |= gate.is_none_or(Value::is_null);
            } else if !simple_operand(operand, env) {
                return None;
            }
        }
        if !scalar_gate {
            return None;
        }
        for item in &plan.projection {
            let column = match item {
                SelectItem::Column { name, .. }
                | SelectItem::Expr {
                    expr: Expr::Column(name),
                    ..
                } => name,
                _ => return None,
            };
            require_output(&mut left, &mut right, column)?;
        }
        for item in &plan.order {
            let Expr::Column(column) = &item.expr else {
                return None;
            };
            require_output(&mut left, &mut right, column)?;
        }
        Some(Self {
            left,
            right,
            predicate,
            on,
            empty,
        })
    }
}

fn require_output(left: &mut Relation<'_>, right: &mut Relation<'_>, column: &str) -> Option<()> {
    if left.owns(right, column) {
        left.require_field(column)
    } else if right.owns(left, column) {
        right.require_field(column)
    } else {
        None
    }
}

fn left_equality<'a>(
    expression: &'a Expr,
    left_source: &Relation<'_>,
    right_source: &Relation<'_>,
) -> Option<(&'a str, &'a Expr)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expression
    else {
        return None;
    };
    if let Expr::Column(column) = left.as_ref() {
        if left_source.owns(right_source, column) {
            return Some((column, right));
        }
    }
    if let Expr::Column(column) = right.as_ref() {
        if left_source.owns(right_source, column) {
            return Some((column, left));
        }
    }
    None
}

fn simple_operand(expression: &Expr, env: &SourceExecutionEnv<'_>) -> bool {
    match expression {
        Expr::Param(index) => env.params.get(*index).is_some(),
        Expr::Null | Expr::BoolLiteral(_) | Expr::IntegerLiteral(_) | Expr::StringLiteral(_) => {
            true
        }
        Expr::Cast {
            expr,
            data_type: DataType::Uuid,
            ..
        } if matches!(expr.as_ref(), Expr::Param(_)) => super::filter::eval_scalar(
            &BatchRow::from_projected_values(Vec::new()),
            expression,
            env.params,
            None,
            env.user_functions,
            None,
            env.session,
        )
        .is_ok(),
        _ => false,
    }
}

/// The gate has no outer references or extra evaluation phases. Multiple
/// rows remain on the generic path, where cardinality errors are lazy.
fn materialized_scalar<'a>(
    ctes: &'a CteContext,
    subquery: &SubqueryExpr,
) -> Option<Option<&'a Value>> {
    if !matches!(subquery.kind, SubqueryKind::Scalar) {
        return None;
    }
    let QueryStatement::Select(select) = &subquery.query.statement else {
        return None;
    };
    let name = match &select.source {
        QuerySource::Cte(name) => name.as_str(),
        QuerySource::Collection(path) => crate::sql::cte_identity::reference_name(path)?,
        _ => return None,
    };
    let [SelectItem::Column { name: column, .. }] = select.projection.as_slice() else {
        return None;
    };
    if !select.ctes.is_empty()
        || select.recursive
        || select.distinct
        || !select.distinct_on.is_empty()
        || select.filter.is_some()
        || !select.group_by.is_empty()
        || select.grouping_subtotal
        || select.having.is_some()
        || !select.order.is_empty()
        || select.limit.is_some()
        || select.offset.is_some()
        || select.set.is_some()
    {
        return None;
    }
    let relation = ctes.get(name)?;
    let reference = crate::sql::ColumnIdentifierPath::parse(column).ok()?;
    if reference.is_qualified() {
        return None;
    }
    let field = reference.implicit_output_label();
    let mut matching = relation.fields.iter().filter(|item| item.name == field);
    matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    match relation.rows.as_slice() {
        [] => Some(None),
        [row] => row
            .iter()
            .find(|(name, _)| name == &field)
            .map(|(_, value)| Some(value)),
        _ => None,
    }
}

fn same_exact_key_type(
    env: &SourceExecutionEnv<'_>,
    left: &Relation<'_>,
    left_key: &str,
    right: &Relation<'_>,
    right_key: &str,
) -> bool {
    let left_type = collection_field_data_type(env, left.collection, left_key);
    let right_type = collection_field_data_type(env, right.collection, right_key);
    left_type == right_type
        && matches!(
            left_type,
            Some(
                DataType::SmallInt
                    | DataType::Int
                    | DataType::BigInt
                    | DataType::Uuid
                    | DataType::Bytea
            )
        )
}

fn snapshot_eligible(
    env: &SourceExecutionEnv<'_>,
    left: &Relation<'_>,
    right: &Relation<'_>,
) -> Result<bool, QueryError> {
    let Some(owner) = env.controls.statement_read() else {
        return Ok(false);
    };
    let Some(database) = super::catalog::relation_database_name(left.collection) else {
        return Ok(false);
    };
    if super::catalog::relation_database_name(right.collection).as_deref() != Some(&database) {
        return Ok(false);
    }
    if let Some(session) = env.session {
        use crate::sql::ast::TransactionIsolation;
        if session.transaction_catalog_overlay().is_some()
            || matches!(
                session.transaction_characteristics().0,
                Some(TransactionIsolation::RepeatableRead | TransactionIsolation::Serializable)
            )
            || session.transaction_storage_overlay()?.lock().has_changes()
        {
            return Ok(false);
        }
    }
    let midge = &env.cassie.midge;
    env.cassie.check_storage_recovery_required()?;
    Ok(owner.matches_current_family(midge, &database)?
        && !midge.collection_uses_column_store(left.collection)?
        && !midge.collection_uses_column_store(right.collection)?)
}

type SelectiveSource = Result<Option<(Vec<Batch>, Vec<String>)>, QueryError>;

pub(in super::super::super) fn try_execute_selective_indexed_join(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
) -> SelectiveSource {
    check_timeout(env.controls)?;
    let limits = env.cassie.runtime.limits();
    if !limits.vectorized_joins_enabled || limits.operator_switching_enabled.is_enabled() {
        return Ok(None);
    }
    let Some(mut selected) = Selected::from_plan(env, plan, ctes) else {
        return Ok(None);
    };
    let Some(keys) = merge_join_keys(selected.on, &selected.left.names, &selected.right.names)
    else {
        return Ok(None);
    };
    let Some(left_key) = join_field_for_collection(&keys.left, &selected.left.qualifier) else {
        return Ok(None);
    };
    let Some(right_key) = join_field_for_collection(&keys.right, &selected.right.qualifier) else {
        return Ok(None);
    };
    if keys.nulls_equal
        || !same_exact_key_type(env, &selected.left, &left_key, &selected.right, &right_key)
        || !snapshot_eligible(env, &selected.left, &selected.right)?
    {
        return Ok(None);
    }
    let Some(index) = usable_scalar_join_index(env, selected.right.collection, &right_key) else {
        return Ok(None);
    };
    if !index.unique
        || index.normalized_fields().len() != 1
        || env
            .session
            .is_some_and(|session| !session.transaction_index_visible(&index, &env.cassie.catalog))
    {
        return Ok(None);
    }
    if selected.empty {
        return finish_retained_join(env, JoinResult::empty(env)?).map(Some);
    }
    if selected.left.require_field(&keys.left).is_none()
        || selected.right.require_field(&keys.right).is_none()
    {
        return Ok(None);
    }
    let context = super::super::super::ExistsResolutionContext {
        cassie: env.cassie,
        session: env.session,
        binding_context: env.binding_context,
        cte_context: ctes,
        user_functions: env.user_functions,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        controls: env.controls,
        outer_row: None,
    };
    let _predicate_memory = exists_projection::reserve_clone(selected.predicate, &context)?;
    let predicate = super::super::super::resolve_exists_expr(&context, selected.predicate)?;
    let indexed = IndexedJoinPlan {
        indexed_side: JoinSide::Right,
        index,
        indexed_scan_fields: selected.right.fields,
        stream_scan_fields: selected.left.fields,
    };
    let spec = IndexedJoinSpec {
        left_collection: selected.left.collection,
        right_collection: selected.right.collection,
        on: selected.on,
        keys: &keys,
        plan: &indexed,
        filter: Some(IndexedFilter {
            predicate: &predicate,
            left_qualifier: &selected.left.qualifier,
            right_qualifier: &selected.right.qualifier,
        }),
        output_budget: usize::MAX,
        traversal: crate::midge::adapter::RowTraversal::CompleteSource,
    };
    let joined = env
        .controls
        .with_explain_phase(ExplainPhase::JoinExecute, None, || {
            execute_indexed_bounded_inner_join(env, &spec, &JoinRetentionContext::default())
        })?;
    finish_retained_join(env, joined).map(Some)
}
