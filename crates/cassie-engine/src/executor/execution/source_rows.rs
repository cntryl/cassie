#[cfg(test)]
#[path = "source_rows/jsonb_key_tests.rs"]
mod jsonb_key_tests;

#[cfg(test)]
#[path = "source_rows/qualification_tests.rs"]
mod qualification_tests;

#[path = "source_rows/expression_keys.rs"]
mod expression_keys;
pub(crate) use expression_keys::{aggregate_signature, expr_key, group_expr_name};
pub(in crate::executor::execution) use expression_keys::{
    legacy_rollup_aggregate_alias, legacy_rollup_expression_key,
};

#[path = "source_rows/distinct_on.rs"]
mod direct_distinct_on;
#[cfg(test)]
#[path = "source_rows/distinct_on_tests.rs"]
mod distinct_on_tests;
#[path = "source_rows/typed.rs"]
mod typed;

#[cfg(test)]
#[path = "source_rows/typed_tests.rs"]
mod typed_tests;

#[cfg(test)]
#[path = "source_rows/operator_memory_tests.rs"]
mod operator_memory_tests;

use crate::types::semantic_index::{Entry, KeyedMap, KeyedSet};
use std::collections::HashMap;

use crate::catalog::qualifier_variants;
use crate::catalog::virtual_views;
use crate::executor::semantic::SemanticKey;
use crate::sql::ast::{Expr, QuerySource, SelectItem, SelectSet, SetOperator};
use crate::types::{ColumnName, DataType, Schema, Value};
use cassie_runtime::controls::QueryExecutionControls;

use super::{
    batch, filter, row_signature, Batch, BatchRow, CassieSession, FunctionMeta, LogicalPlan,
    QueryError,
};

type SetMemory = Vec<cassie_runtime::controls::QueryMemoryReservation>;

pub(super) fn schema_text_fields(schema: &Schema) -> Vec<String> {
    schema
        .fields
        .iter()
        .filter(|field| field.data_type == DataType::Text)
        .map(|field| field.name.clone())
        .collect()
}

pub(super) fn qualify_batches(batches: Vec<Batch>, qualifier: &str) -> Vec<Batch> {
    let mut qualifier = RowQualifier::new(qualifier);
    batches
        .into_iter()
        .map(|batch| {
            batch
                .into_iter()
                .map(|row| qualifier.qualify(row))
                .collect()
        })
        .collect()
}

pub(super) fn clone_outer_row(
    outer_row: &BatchRow,
    controls: &QueryExecutionControls,
) -> Result<BatchRow, QueryError> {
    use cassie_runtime::memory::retained::add;
    use std::mem::size_of;
    super::super::check_timeout(controls)?;
    let bytes = add(
        add(
            outer_row.owned_body_bytes()?,
            outer_row.pending_lookup_bytes()?,
        )?,
        size_of::<BatchRow>()
            + size_of::<cassie_runtime::controls::QueryMemoryReservation>()
            + 4 * size_of::<usize>(),
    )?;
    let memory = std::sync::Arc::new(controls.reserve_query_memory(bytes)?);
    outer_row
        .clone()
        .retain_operator_memory(controls, memory)
        .map_err(Into::into)
}

pub(super) fn attach_outer_scope(
    batches: Vec<Batch>,
    outer_row: &BatchRow,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let outer_scope = std::sync::Arc::new(clone_outer_row(outer_row, controls)?);
    Ok(batches
        .into_iter()
        .map(|batch| {
            batch
                .into_iter()
                .map(|row| row.with_outer_scope(std::sync::Arc::clone(&outer_scope)))
                .collect()
        })
        .collect())
}

/// Logical source intent is independent of result-admission and page caps.
pub(in crate::executor::execution) fn source_traversal(
    plan: &LogicalPlan,
) -> cassie_storage::adapter::RowTraversal<'static> {
    if plan.limit_value().is_some()
        && plan.order.is_empty()
        && plan.group_by.is_empty()
        && plan.having.is_none()
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.set.is_none()
        && !plan_uses_aggregate(plan)
        && !plan
            .projection
            .iter()
            .any(|item| matches!(item, SelectItem::WindowFunction { .. }))
    {
        cassie_storage::adapter::RowTraversal::VisitedRows
    } else {
        cassie_storage::adapter::RowTraversal::CompleteSource
    }
}

pub(super) fn source_row_budget(plan: &LogicalPlan, max_result_rows: usize) -> Option<usize> {
    if plan.filter.is_some()
        || plan.having.is_some()
        || plan.offset_value().unwrap_or(0) > 0
        || plan.set.is_some()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.ctes.is_empty()
        || !plan.group_by.is_empty()
        || !plan.order.is_empty()
        || plan_uses_aggregate(plan)
        || plan.projection.iter().any(|item| {
            !matches!(item, SelectItem::Wildcard | SelectItem::Column { .. })
                && !matches!(
                    item,
                    SelectItem::Expr {
                        expr: Expr::Column(_),
                        ..
                    }
                )
        })
    {
        return None;
    }

    let result_cap = max_result_rows.saturating_add(1);
    let limit = plan
        .limit_value()
        .and_then(|limit| usize::try_from(limit.max(0)).ok())
        .unwrap_or(result_cap);
    Some(limit.min(result_cap))
}

pub(in crate::executor::execution) fn source_contains_lateral(source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_contains_lateral(source)
        }
        QuerySource::Join { left, right, .. } => {
            source_contains_lateral(left) || source_contains_lateral(right)
        }
        QuerySource::Subquery { lateral, .. } | QuerySource::TableFunction { lateral, .. } => {
            *lateral
        }
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

pub(in crate::executor::execution) fn qualify_row(row: BatchRow, qualifier: &str) -> BatchRow {
    RowQualifier::new(qualifier).qualify(row)
}

/// Adds `qualifier.column` aliases to one relation's rows. Rows with equal
/// names share one set of aliases, however many rows the relation has.
pub(in crate::executor::execution) struct RowQualifier {
    relation: String,
    qualifiers: Vec<String>,
    shapes: batch::ShapeCache,
}

impl RowQualifier {
    pub(in crate::executor::execution) fn new(qualifier: &str) -> Self {
        Self {
            relation: qualifier.to_owned(),
            qualifiers: qualifier_variants(qualifier),
            shapes: batch::ShapeCache::new(),
        }
    }

    /// What [`Self::qualify`] allocates for `row`: nothing when the row
    /// before it had the same names.
    pub(in crate::executor::execution) fn pending_bytes(
        &self,
        row: &BatchRow,
    ) -> Result<usize, cassie_runtime::CassieError> {
        if self.shapes.covers(row) {
            return Ok(0);
        }
        super::source_collection::row_qualification_bytes(&self.relation, row)
    }

    /// The names under which the relation's columns can be qualified.
    pub(in crate::executor::execution) fn qualifiers(&self) -> &[String] {
        &self.qualifiers
    }

    pub(in crate::executor::execution) fn qualify(&mut self, row: BatchRow) -> BatchRow {
        let qualifiers = &self.qualifiers;
        self.shapes.realias(row, |entries, existing| {
            let mut aliases = Vec::with_capacity(existing.len() + entries.len() * qualifiers.len());
            aliases.extend_from_slice(existing);
            for (index, (name, _)) in entries.iter().enumerate() {
                for qualifier in qualifiers {
                    aliases.push((format!("{qualifier}.{name}").into(), index));
                }
            }
            aliases
        })
    }
}

pub(in crate::executor::execution) fn combine_rows(
    left: &BatchRow,
    right: &BatchRow,
) -> Result<BatchRow, QueryError> {
    combine_all(&[left, right])
}

/// The rows' entries and aliases side by side, exactly as folding
/// [`combine_rows`] over them from the left builds them, in one pass.
pub(in crate::executor::execution) fn combine_all(
    rows: &[&BatchRow],
) -> Result<BatchRow, QueryError> {
    let width = rows.iter().fold(0_usize, |width, row| {
        width.saturating_add(row.entries().len())
    });
    let data_types = rows
        .iter()
        .any(|row| !row.data_types().is_empty())
        .then(|| {
            let mut types = Vec::with_capacity(width);
            for row in rows {
                for index in 0..row.entries().len() {
                    types.push(
                        row.data_types()
                            .get(index)
                            .cloned()
                            .unwrap_or(crate::types::DataType::Null),
                    );
                }
            }
            types.into()
        });
    let mut values = Vec::with_capacity(width);
    let mut aliases = Vec::with_capacity(rows.iter().fold(0_usize, |count, row| {
        count.saturating_add(row.aliases().len())
    }));
    let mut operator_memory = None;
    for (position, row) in rows.iter().enumerate() {
        let offset = values.len();
        values.extend(row.entries().iter().cloned());
        aliases.extend(
            row.aliases()
                .iter()
                .map(|(name, index)| (name.clone(), offset + index)),
        );
        operator_memory = if position == 0 {
            row.operator_memory()
        } else {
            crate::executor::batch::OperatorMemory::merge(operator_memory, row.operator_memory())?
        };
    }
    Ok(BatchRow::with_aliases(values, aliases)
        .with_optional_data_types(data_types)
        .with_operator_memory(operator_memory))
}

pub(in crate::executor::execution) fn row_columns(rows: &[BatchRow]) -> Vec<String> {
    let mut columns = Vec::new();
    for row in rows {
        for (column, _) in row.entries() {
            if !columns.iter().any(|known| column == known) {
                columns.push(column.to_string());
            }
        }
    }
    columns
}

pub(in crate::executor::execution) fn row_lookup_columns(rows: &[BatchRow]) -> Vec<String> {
    let mut columns = row_columns(rows);
    for row in rows {
        for (column, _) in row.aliases() {
            if !columns.iter().any(|known| column == known) {
                columns.push(column.to_string());
            }
        }
    }
    columns
}

pub(super) fn materialize_virtual_rows(rows: Vec<virtual_views::VirtualRow>) -> Vec<Batch> {
    batch::chunk_rows(
        rows.into_iter().map(BatchRow::new).collect::<Vec<_>>(),
        batch::DEFAULT_BATCH_SIZE,
    )
}

pub(super) fn project_rows_to_schema(
    rows: Vec<BatchRow>,
    schema: &Schema,
    relation: &str,
) -> Result<Vec<BatchRow>, QueryError> {
    let mut projected = Vec::with_capacity(rows.len());
    for row in rows {
        let operator_memory = row.operator_memory();
        let query_memory = row.query_memory();
        let entries = row.into_entries();
        if entries.len() < schema.fields.len() {
            return Err(QueryError::General(format!(
                "view '{}' produced {} columns but schema expects {}",
                relation,
                entries.len(),
                schema.fields.len()
            )));
        }

        let mut values = Vec::with_capacity(schema.fields.len());
        for (field, (_name, value)) in schema.fields.iter().zip(entries) {
            values.push((field.name.as_str().into(), value));
        }
        projected.push(
            BatchRow::new(values)
                .with_query_memory(query_memory)
                .with_operator_memory(operator_memory),
        );
    }
    Ok(projected)
}

/// Runs the whole-plan projection's DISTINCT and reports completed work.
pub(super) fn apply_projected_distinct(
    projected: &mut crate::executor::projection::OwnedExpanded,
    controls: &QueryExecutionControls,
    terminal_key: Option<TerminalDistinctKey>,
) -> Result<(), QueryError> {
    let row_count = |batches: &[Batch]| batches.iter().map(Vec::len).sum::<usize>();
    let input_rows = tracing::enabled!(target: "cassie::typed_profile", tracing::Level::TRACE)
        .then(|| row_count(projected.batches()));
    let unique =
        if let Some(key) = terminal_key.filter(|_| !controls.uses_relational_cte_boundary()) {
            key.proves_unique(projected.batches(), controls)?
        } else {
            false
        };
    if unique {
        projected.require_accounted_flatten(controls)?;
    } else {
        projected.transform(|batches| distinct_batches(batches, controls))?;
    }
    super::settle_batches(controls, projected.batches_mut())?;
    if unique {
        controls.check_interruption()?;
        crate::executor::typed_batch::relational_diagnostics::publish(
            "distinct",
            "verified_terminal_order",
        );
    }
    if let Some(input_rows) = input_rows {
        tracing::trace!(target: "cassie::typed_profile", event = "projection_distinct_work",
            path = if unique { "verified_terminal_order" } else { "generic" },
            input_rows, generic_input_rows = if unique { 0 } else { input_rows },
            output_rows = row_count(projected.batches()),
        );
    }
    Ok(())
}

/// A direct projected ordinal from a successfully completed terminal chain.
#[derive(Clone, Copy)]
pub(super) struct TerminalDistinctKey {
    column: usize,
    width: usize,
    descending: bool,
}

impl TerminalDistinctKey {
    pub(super) const fn new(column: usize, width: usize, descending: bool) -> Self {
        Self {
            column,
            width,
            descending,
        }
    }

    fn proves_unique(
        self,
        batches: &[Batch],
        controls: &QueryExecutionControls,
    ) -> Result<bool, QueryError> {
        controls.check_interruption()?;
        let mut previous = None;
        for (position, row) in batches.iter().flatten().enumerate() {
            controls.check_interruption_at(position)?;
            let entries = row.entries();
            let types = row.data_types();
            if entries.len() != self.width || (!types.is_empty() && types.len() != self.width) {
                return Ok(false);
            }
            let Some((_, Value::Int64(current))) = entries.get(self.column) else {
                return Ok(false);
            };
            if previous.is_some_and(|prior| {
                if self.descending {
                    prior <= *current
                } else {
                    prior >= *current
                }
            }) {
                return Ok(false);
            }
            if entries
                .iter()
                .enumerate()
                .any(|(slot, (_, value))| !plain_terminal_cell(value, types.get(slot)))
            {
                return Ok(false);
            }
            previous = Some(*current);
        }
        controls.check_interruption()?;
        Ok(previous.is_some())
    }
}

const fn plain_terminal_cell(value: &Value, data_type: Option<&DataType>) -> bool {
    match data_type {
        None => matches!(value, Value::Int64(_) | Value::String(_) | Value::Null),
        Some(DataType::SmallInt | DataType::Int | DataType::BigInt) => {
            matches!(value, Value::Int64(_) | Value::Null)
        }
        Some(DataType::Text) => matches!(value, Value::String(_) | Value::Null),
        Some(DataType::Null) => matches!(value, Value::Null),
        _ => false,
    }
}

pub(super) fn distinct_batches(
    batches: Vec<Batch>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    if !controls.uses_relational_cte_boundary() {
        return typed::distinct_batches(batches, controls);
    }
    // Keep the first occurrence of each row in input order: the input is
    // already sorted by ORDER BY, and DISTINCT must not reorder it.
    let mut seen = KeyedSet::<SemanticKey>::new(Some(controls))?;
    let mut rows = Vec::new();
    let mut memory = Vec::new();
    for row in batch::flatten_batches(batches) {
        super::check_timeout(controls)?;
        let signature = row_signature(&row, controls)?;
        let bytes = signature
            .estimated_bytes()
            .saturating_add(serde_json::to_vec(row.entries()).map_or_default(|bytes| bytes.len()));
        if seen.insert(signature)? {
            memory.push(controls.reserve_query_memory(bytes)?);
            rows.push(row);
        }
    }
    super::check_timeout(controls)?;
    crate::executor::typed_batch::relational_diagnostics::publish(
        "distinct",
        "scalar_cte_materialization",
    );
    Ok(batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE))
}

pub(super) fn distinct_on_batches(
    batches: Vec<Batch>,
    distinct_on: &[Expr],
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let boundary = if controls.uses_relational_cte_boundary() {
        "scalar_cte_materialization"
    } else {
        "scalar_expression_distinct_on"
    };
    let scalar = |batches| {
        let output = scalar_distinct_on_batches(
            batches,
            distinct_on,
            params,
            search_context,
            user_functions,
            session,
            controls,
        )?;
        crate::executor::typed_batch::relational_diagnostics::publish("distinct_on", boundary);
        Ok(output)
    };
    if controls.uses_relational_cte_boundary()
        || distinct_on
            .iter()
            .any(|expr| !matches!(expr, Expr::Column(_)))
    {
        super::check_timeout(controls)?;
        return scalar(batches);
    }
    direct_distinct_on::apply(batches, distinct_on, controls, scalar)
}

fn scalar_distinct_on_batches(
    batches: Vec<Batch>,
    distinct_on: &[Expr],
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    distinct_on_resolving(
        batches,
        distinct_on,
        user_functions,
        controls,
        &|row, expr| {
            filter::evaluate_expr_value(
                row,
                expr,
                params,
                search_context,
                user_functions,
                session,
                None,
            )
        },
    )
}

/// Keeps the first row of each `DISTINCT ON` key, whose values `evaluate` reads.
pub(super) fn distinct_on_resolving(
    batches: Vec<Batch>,
    distinct_on: &[Expr],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    evaluate: &dyn Fn(&BatchRow, &Expr) -> Result<Value, QueryError>,
) -> Result<Vec<Batch>, QueryError> {
    let mut seen = KeyedSet::<SemanticKey>::new(Some(controls))?;
    let mut rows = Vec::new();
    let mut memory = Vec::new();
    for row in batch::flatten_batches(batches) {
        super::check_timeout(controls)?;
        let values = distinct_on
            .iter()
            .map(|expr| evaluate(&row, expr))
            .collect::<Result<Vec<_>, _>>()?;
        let keys = distinct_on
            .iter()
            .zip(&values)
            .map(|(expr, value)| {
                crate::executor::array_order::key(&row, expr, value, user_functions, Some(controls))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let key = SemanticKey::from_semantic_values(keys);
        let key_bytes = key.estimated_bytes();
        if seen.insert(key)? {
            let row_bytes = serde_json::to_vec(row.entries()).map_or_default(|bytes| bytes.len());
            memory.push(controls.reserve_query_memory(key_bytes.saturating_add(row_bytes))?);
            rows.push(row);
        }
    }
    Ok(batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE))
}

pub(super) fn apply_set_operation(
    left: Vec<BatchRow>,
    right: Vec<BatchRow>,
    left_output_names: &[ColumnName],
    set: &SelectSet,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    super::check_timeout(controls)?;
    validate_set_width(&left, &right)?;
    if !controls.uses_relational_cte_boundary() {
        return typed::set(left, right, left_output_names, set.operator, controls);
    }
    let right = rekey_set_rows(left_output_names, right);
    let output: Result<_, QueryError> = match set.operator {
        SetOperator::IntersectAll | SetOperator::ExceptAll => {
            typed::set(left, right, left_output_names, set.operator, controls)
        }
        SetOperator::UnionAll => sort_union_all_rows(left, right, controls),
        SetOperator::Union => {
            let mut rows = left;
            rows.extend(right);
            let mut unique = KeyedMap::<SemanticKey, BatchRow>::new(Some(controls))?;
            let mut memory = Vec::new();
            for row in rows {
                super::check_timeout(controls)?;
                let signature = row_signature(&row, controls)?;
                let signature_bytes = signature.estimated_bytes();
                if let Entry::Vacant(entry) = unique.entry(signature)? {
                    memory.push(controls.reserve_query_memory(signature_bytes)?);
                    entry.insert(row);
                }
            }
            Ok(unique
                .into_sorted_entries()?
                .into_iter()
                .map(|(_, value)| value)
                .collect())
        }
        SetOperator::Intersect => {
            let (right_signatures, mut memory) = set_signatures(&right, controls)?;
            let mut unique = KeyedMap::<SemanticKey, BatchRow>::new(Some(controls))?;
            for row in left {
                super::check_timeout(controls)?;
                let signature = row_signature(&row, controls)?;
                if !right_signatures.contains(&signature) {
                    continue;
                }
                let signature_bytes = signature.estimated_bytes();
                if let Entry::Vacant(entry) = unique.entry(signature)? {
                    memory.push(controls.reserve_query_memory(signature_bytes)?);
                    entry.insert(row);
                }
            }
            Ok(unique
                .into_sorted_entries()?
                .into_iter()
                .map(|(_, value)| value)
                .collect())
        }
        SetOperator::Except => {
            let (right_signatures, mut memory) = set_signatures(&right, controls)?;
            let mut unique = KeyedMap::<SemanticKey, BatchRow>::new(Some(controls))?;
            for row in left {
                super::check_timeout(controls)?;
                let signature = row_signature(&row, controls)?;
                if right_signatures.contains(&signature) {
                    continue;
                }
                let signature_bytes = signature.estimated_bytes();
                if let Entry::Vacant(entry) = unique.entry(signature)? {
                    memory.push(controls.reserve_query_memory(signature_bytes)?);
                    entry.insert(row);
                }
            }
            Ok(unique
                .into_sorted_entries()?
                .into_iter()
                .map(|(_, value)| value)
                .collect())
        }
    };
    let output = output?;
    super::check_timeout(controls)?;
    crate::executor::typed_batch::relational_diagnostics::publish(
        "set",
        "scalar_cte_materialization",
    );
    Ok(output)
}

fn sort_union_all_rows(
    mut left: Vec<BatchRow>,
    right: Vec<BatchRow>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    use crate::executor::semantic::SemanticValue;
    use cassie_runtime::memory::retained::{add, mul};
    use std::mem::size_of;
    let count = add(left.len(), right.len())?;
    let mut bytes = mul(
        count,
        add(
            mul(2, size_of::<(SemanticKey, BatchRow)>())?,
            size_of::<BatchRow>(),
        )?,
    )?;
    for row in left.iter().chain(&right) {
        super::check_timeout(controls)?;
        bytes = add(bytes, mul(row.entries().len(), size_of::<SemanticValue>())?)?;
        for (index, (_, value)) in row.entries().iter().enumerate() {
            bytes = add(
                bytes,
                crate::executor::sort::accounting::conversion_bytes(
                    value,
                    row.data_types().get(index),
                )?,
            )?;
        }
    }
    // Admit decorated tuples, key slots and stable-sort scratch before any new backing.
    let _workspace = controls.reserve_query_memory(bytes)?;
    left.extend(right);
    let mut keyed = left
        .into_iter()
        .map(|row| Ok((row_signature(&row, controls)?, row)))
        .collect::<Result<Vec<_>, QueryError>>()?;
    keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
    super::check_timeout(controls)?;
    Ok(keyed.into_iter().map(|(_, row)| row).collect())
}

fn set_signatures(
    rows: &[BatchRow],
    controls: &QueryExecutionControls,
) -> Result<(KeyedSet<SemanticKey>, SetMemory), QueryError> {
    let mut signatures = KeyedSet::new(Some(controls))?;
    let mut memory = Vec::new();
    for row in rows {
        super::check_timeout(controls)?;
        let signature = row_signature(row, controls)?;
        let signature_bytes = signature.estimated_bytes();
        if signatures.insert(signature)? {
            memory.push(controls.reserve_query_memory(signature_bytes)?);
        }
    }
    Ok((signatures, memory))
}

/// A set operation's rows all carry the left input's names.
fn rekey_set_rows(left_names: &[ColumnName], mut right: Vec<BatchRow>) -> Vec<BatchRow> {
    if !left_names.is_empty() {
        for row in &mut right {
            row.rename(left_names);
        }
    }
    right
}

pub(in crate::executor::execution) fn slice_rows(
    rows: Vec<BatchRow>,
    offset: Option<i64>,
    limit: Option<i64>,
) -> Vec<BatchRow> {
    let offset = offset
        .and_then(|value| usize::try_from(value.max(0)).ok())
        .unwrap_or(0);
    let limit = limit.and_then(|value| usize::try_from(value.max(0)).ok());
    let iter = rows.into_iter().skip(offset);
    match limit {
        Some(limit) => iter.take(limit).collect(),
        None => iter.collect(),
    }
}

pub(super) fn validate_set_width(left: &[BatchRow], right: &[BatchRow]) -> Result<(), QueryError> {
    let left_width = left.first().map(|row| row.entries().len());
    let right_width = right.first().map(|row| row.entries().len());
    if let (Some(left_width), Some(right_width)) = (left_width, right_width) {
        if left_width != right_width {
            return Err(QueryError::General(format!(
                "set operation column count mismatch: {left_width} != {right_width}"
            )));
        }
    }
    Ok(())
}

pub(super) fn plan_uses_aggregate(plan: &LogicalPlan) -> bool {
    !plan.group_by.is_empty()
        || plan.having.is_some()
        || crate::sql::functions::projection_or_order_has_aggregate(&plan.projection, &plan.order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_add_qualified_lookup_without_duplicate_entries() {
        // Arrange
        let row = BatchRow::new(vec![
            ("user_key".into(), Value::Int64(7)),
            ("name".into(), Value::String("alpha".to_string())),
        ]);

        // Act
        let qualified = qualify_row(row, "postgres.public.users");

        // Assert
        assert_eq!(qualified.entries().len(), 2);
        assert_eq!(qualified.get("user_key"), Some(&Value::Int64(7)));
        assert_eq!(qualified.get("users.user_key"), Some(&Value::Int64(7)));
        assert_eq!(
            qualified.get("public.users.user_key"),
            Some(&Value::Int64(7))
        );
        assert_eq!(
            qualified.get("postgres.public.users.user_key"),
            Some(&Value::Int64(7))
        );
    }

    #[test]
    fn should_preserve_qualified_lookup_when_combining_rows() {
        // Arrange
        let left = qualify_row(
            BatchRow::new(vec![("user_key".into(), Value::Int64(7))]),
            "postgres.public.users",
        );
        let right = qualify_row(
            BatchRow::new(vec![("total".into(), Value::Int64(42))]),
            "postgres.public.orders",
        );

        // Act
        let combined = combine_rows(&left, &right).expect("combined row");

        // Assert
        assert_eq!(combined.entries().len(), 2);
        assert_eq!(combined.get("users.user_key"), Some(&Value::Int64(7)));
        assert_eq!(combined.get("orders.total"), Some(&Value::Int64(42)));
        assert_eq!(combined.get("public.orders.total"), Some(&Value::Int64(42)));
    }

    #[test]
    fn should_include_aliases_in_lookup_columns_without_expanding_entries() {
        // Arrange
        let rows = vec![qualify_row(
            BatchRow::new(vec![("user_key".into(), Value::Int64(7))]),
            "postgres.public.users",
        )];

        // Act
        let output_columns = row_columns(&rows);
        let lookup_columns = row_lookup_columns(&rows);

        // Assert
        assert_eq!(output_columns, vec!["user_key".to_string()]);
        assert!(lookup_columns.contains(&"user_key".to_string()));
        assert!(lookup_columns.contains(&"users.user_key".to_string()));
        assert!(lookup_columns.contains(&"public.users.user_key".to_string()));
        assert!(lookup_columns.contains(&"postgres.public.users.user_key".to_string()));
    }
}

#[cfg(test)]
#[path = "source_rows/outer_scope_admission_tests.rs"]
mod outer_scope_admission_tests;
