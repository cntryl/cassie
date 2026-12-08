//! Compact execution for paired direct ROWS value windows on a `RowStore` relation.
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::HashMap;
use std::mem::size_of;

use crate::app::{Cassie, CassieSession, SessionRowCursor};
use crate::catalog::{CollectionSchema, CollectionStorageMode, FunctionMeta};
use crate::executor::retained_memory::{add, mul};
use crate::executor::typed_batch::relational_diagnostics;
use crate::executor::{ColumnMeta, QueryResult};
use crate::midge::adapter::{DocumentRef, RowDecode};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, OrderExpr, QuerySource};
use crate::types::DataType;

use super::{
    frame_row_bounds, stable_order, AdmittedWindowBuffer, NullsOrder, QueryError,
    QueryExecutionControls, SelectItem, SortDirection, Value, WindowFrame, WindowFrameExclusion,
    WindowFrameUnit,
};

const PAGE_ROWS: usize = 64;

struct Frame<'a> {
    bounds: &'a WindowFrame,
    first: bool,
}

struct Selection<'a> {
    collection: &'a str,
    partition: &'a str,
    score: &'a str,
    final_key: &'a str,
    frames: [Frame<'a>; 2],
}

impl<'a> Selection<'a> {
    fn from_plan(plan: &'a LogicalPlan) -> Option<Self> {
        let QuerySource::Collection(collection) = &plan.source else {
            return None;
        };
        let [partition, score, final_key] = plan.order.as_slice() else {
            return None;
        };
        let partition = column_order(partition)?;
        let score = column_order(score)?;
        let final_key = column_order(final_key)?;
        let [SelectItem::Column {
            name: selected_partition,
            alias: None,
        }, SelectItem::Column {
            name: selected_score,
            alias: None,
        }, first, second] = plan.projection.as_slice()
        else {
            return None;
        };
        if selected_partition != partition
            || selected_score != score
            || partition == final_key
            || partition == score
            || score == final_key
        {
            return None;
        }
        let (first, first_alias) = frame(first, partition, score, final_key)?;
        let (second, second_alias) = frame(second, partition, score, final_key)?;
        if first.first == second.first || first_alias == second_alias {
            return None;
        }
        Some(Self {
            collection,
            partition,
            score,
            final_key,
            frames: [first, second],
        })
    }

    fn schema_compatible(&self, schema: &CollectionSchema) -> bool {
        schema
            .field(self.partition)
            .is_some_and(|field| field.name == self.partition && field.data_type == DataType::Text)
            && schema.field(self.final_key).is_some_and(|field| {
                field.name == self.final_key && field.data_type == DataType::Text
            })
            && schema.field(self.score).is_some_and(|field| {
                field.name == self.score
                    && matches!(
                        field.data_type,
                        DataType::SmallInt | DataType::Int | DataType::BigInt
                    )
            })
    }

    fn fields(&self) -> [&'a str; 3] {
        [self.partition, self.score, self.final_key]
    }
}

fn plain_identifier(name: &str) -> bool {
    // Match only direct, unquoted fields with the same storage and SQL spelling.
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn column_order(item: &OrderExpr) -> Option<&str> {
    let Expr::Column(name) = &item.expr else {
        return None;
    };
    (matches!(item.direction, SortDirection::Asc)
        && matches!(item.nulls, None | Some(NullsOrder::Last))
        && plain_identifier(name))
    .then_some(name)
}

fn frame<'a>(
    select: &'a SelectItem,
    partition: &str,
    score: &str,
    final_key: &str,
) -> Option<(Frame<'a>, &'a str)> {
    let SelectItem::WindowFunction {
        function,
        alias: Some(alias),
    } = select
    else {
        return None;
    };
    let first = function.name.eq_ignore_ascii_case("first_value");
    if !first && !function.name.eq_ignore_ascii_case("last_value") {
        return None;
    }
    let [Expr::Column(argument)] = function.args.as_slice() else {
        return None;
    };
    let [Expr::Column(partition_key)] = function.partition_by.as_slice() else {
        return None;
    };
    let [order] = function.order_by.as_slice() else {
        return None;
    };
    let bounds = function.frame.as_ref()?;
    if argument != score
        || partition_key != partition
        || column_order(order)? != score
        || function.filter.is_some()
        || bounds.unit != WindowFrameUnit::Rows
        || bounds.exclusion != WindowFrameExclusion::NoOthers
        || !plain_identifier(alias)
        || [partition, score, final_key].contains(&alias.as_str())
    {
        return None;
    }
    Some((Frame { bounds, first }, alias))
}

struct PageSource<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    controls: &'a QueryExecutionControls,
    selection: Selection<'a>,
}

impl PageSource<'_> {
    fn open(&self) -> Result<Option<SessionRowCursor>, QueryError> {
        let fields = self.selection.fields().map(str::to_owned).to_vec();
        Ok(self.cassie.open_session_row_cursor(
            self.session,
            self.selection.collection,
            RowDecode::ProjectedHistorical(fields),
            self.controls,
        )?)
    }

    fn visit<T>(
        &self,
        mut cursor: SessionRowCursor,
        mut state: T,
        mut visit: impl FnMut(&mut T, &DocumentRef) -> Result<bool, QueryError>,
    ) -> Result<Option<T>, QueryError> {
        let mut visited = 0;
        loop {
            self.controls.check_interruption()?;
            let page =
                cursor.next_accounted_documents(&self.cassie.midge, PAGE_ROWS, self.controls)?;
            if page.is_empty() {
                self.record_scan(visited);
                return Ok(Some(state));
            }
            // Account actual storage visits even if the eligibility pass declines
            // on one of the rows already fetched in the last page.
            visited = add(visited, page.len())?;
            for input in &page {
                self.controls.check_interruption()?;
                if !visit(&mut state, input.document())? {
                    self.record_scan(visited);
                    return Ok(None);
                }
            }
        }
    }

    fn record_scan(&self, rows: usize) {
        let runtime = self.cassie.runtime();
        runtime.record_storage_access("data", false, true);
        runtime.record_read_path_collection_scan(
            self.selection.collection,
            self.selection.fields().len(),
            rows,
        );
        runtime.record_parallel_scan_fallback();
    }
}

struct Projected<'a> {
    partition: Option<&'a str>,
    score: Option<i64>,
    final_key: Option<&'a str>,
}

impl<'a> Projected<'a> {
    fn from_document(document: &'a DocumentRef, selection: &Selection<'_>) -> Option<Self> {
        let object = document.payload.as_object()?;
        let field = |name| object.get(name).filter(|value| !value.is_null());

        Some(Self {
            partition: match field(selection.partition) {
                Some(value) => Some(value.as_str()?),
                None => None,
            },
            score: match field(selection.score) {
                Some(value) => Some(value.as_i64()?),
                None => None,
            },
            final_key: match field(selection.final_key) {
                Some(value) => Some(value.as_str()?),
                None => None,
            },
        })
    }
}

struct Row {
    identity: String,
    partition: Value,
    score: Option<i64>,
    final_key: Option<String>,
    frame_values: [Option<i64>; 2],
}

impl Row {
    fn push(
        rows: &mut AdmittedWindowBuffer<Self>,
        document: &DocumentRef,
        selection: &Selection<'_>,
    ) -> Result<(), QueryError> {
        let projected =
            Projected::from_document(document, selection).ok_or_else(changed_snapshot)?;
        let bytes = add(
            document.id.len(),
            add(
                projected.partition.map_or(0, str::len),
                projected.final_key.map_or(0, str::len),
            )?,
        )?;
        if rows.values.len() == rows.values.capacity() {
            return Err(changed_snapshot());
        }
        rows.memory.try_grow(bytes)?;
        rows.values.push(Self {
            identity: document.id.clone(),
            partition: projected
                .partition
                .map_or(Value::Null, |value| Value::String(value.to_owned())),
            score: projected.score,
            final_key: projected.final_key.map(str::to_owned),
            frame_values: [None; 2],
        });
        Ok(())
    }

    fn partition_key(&self) -> Option<&str> {
        match &self.partition {
            Value::String(value) => Some(value),
            _ => None,
        }
    }
}

fn changed_snapshot() -> QueryError {
    QueryError::General(
        "framed window source changed inside the captured statement read".to_owned(),
    )
}

fn compare_nullable<T: Ord>(left: Option<T>, right: Option<T>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_row(left: &Row, right: &Row, final_order: bool) -> Ordering {
    compare_nullable(left.partition_key(), right.partition_key())
        .then_with(|| compare_nullable(left.score, right.score))
        .then_with(|| {
            if final_order {
                compare_nullable(left.final_key.as_deref(), right.final_key.as_deref())
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| compare_tie_prefix(&left.identity, &right.identity))
}

/// Full row ties start with the raw, unique storage identity and a delimiter.
/// Compared as a virtual byte sequence, these prefixes distinguish any two
/// delimiter-free identities before any of the unselected fields are needed.
fn compare_tie_prefix(left: &str, right: &str) -> Ordering {
    left.bytes()
        .chain(std::iter::once(b'|'))
        .cmp(right.bytes().chain(std::iter::once(b'|')))
}

fn evaluate_frames(
    rows: &mut [Row],
    frames: &[Frame<'_>; 2],
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let order = stable_order::order_by(rows.len(), controls, |left, right| {
        Ok(compare_row(&rows[left], &rows[right], false))
    })?;
    let mut start = 0;
    while start < order.values.len() {
        controls.check_interruption()?;
        let mut end = start + 1;
        while end < order.values.len()
            && rows[order.values[start]].partition_key() == rows[order.values[end]].partition_key()
        {
            controls.check_interruption()?;
            end += 1;
        }
        let partition = &order.values[start..end];
        for (position, index) in partition.iter().copied().enumerate() {
            controls.check_interruption()?;
            let values = frames.each_ref().map(|frame| {
                let (first, last) = frame_row_bounds(position, partition.len(), frame.bounds)?;
                let target = if frame.first { first } else { last };
                rows[partition[target]].score
            });
            rows[index].frame_values = values;
        }
        start = end;
    }
    Ok(())
}

fn build_result(
    controls: &QueryExecutionControls,
    columns: &[ColumnMeta],
    rows: &[Row],
) -> Result<QueryResult, QueryError> {
    let order = stable_order::order_by(rows.len(), controls, |left, right| {
        Ok(compare_row(&rows[left], &rows[right], true))
    })?;
    let mut result = QueryResult::try_builder(controls)?;
    for column in columns {
        result.try_push_column(column)?;
    }
    for &index in &order.values {
        controls.check_interruption()?;
        let row = &rows[index];
        let [first, second] = row.frame_values;
        let score = row.score.map_or(Value::Null, Value::Int64);
        let first = first.map_or(Value::Null, Value::Int64);
        let second = second.map_or(Value::Null, Value::Int64);
        result.try_push_values([&row.partition, &score, &first, &second].into_iter())?;
    }
    result.try_set_command("SELECT")?;
    result.set_returns_rows();
    Ok(result.finish()?)
}

fn collect_rows(source: &PageSource<'_>) -> Result<Option<AdmittedWindowBuffer<Row>>, QueryError> {
    let Some(probe) = source.open()? else {
        return Ok(None);
    };
    // Decline before compact conversion. With an identity containing the tie
    // delimiter, its raw prefix could overlap another row's full tie text.
    let Some(count) = source.visit(probe, 0, |count, document| {
        if document.id.contains('|')
            || Projected::from_document(document, &source.selection).is_none()
        {
            return Ok(false);
        }
        *count = add(*count, 1)?;
        Ok(true)
    })?
    else {
        return Ok(None);
    };
    if count > source.controls.max_result_rows {
        return Err(QueryError::General(format!(
            "query result row limit exceeded: {count} > {}",
            source.controls.max_result_rows
        )));
    }
    let cursor = source.open()?.ok_or_else(changed_snapshot)?;
    let rows = source
        .visit(
            cursor,
            AdmittedWindowBuffer::new(count, source.controls)?,
            |rows, document| {
                Row::push(rows, document, &source.selection)?;
                Ok(true)
            },
        )?
        .ok_or_else(changed_snapshot)?;
    if rows.values.len() != count {
        return Err(changed_snapshot());
    }
    Ok(Some(rows))
}

pub(in crate::executor::execution) fn try_run(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<QueryResult>, QueryError> {
    let Some(selection) = Selection::from_plan(plan) else {
        return Ok(None);
    };
    if !plan.ctes.is_empty()
        || plan.filter.is_some()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.grouping_subtotal
        || plan.having.is_some()
        || plan.set.is_some()
        || plan.limit.is_some()
        || plan.offset.is_some()
        || cassie.catalog.collection_storage_mode(selection.collection)
            != Some(CollectionStorageMode::RowStore)
        || cassie
            .catalog
            .get_materialized_projection(selection.collection)
            .is_some()
        || cassie.catalog.get_view(selection.collection).is_some()
    {
        return Ok(None);
    }
    // The adapter otherwise opens an independent native transaction when the
    // installed statement scope belongs to a different database.
    let collection = cassie.midge.canonical_collection_name(selection.collection);
    let database = crate::catalog::relation_database_name(&collection);
    let database = database.as_deref().unwrap_or(&cassie.default_database);
    if !controls
        .statement_read()
        .is_some_and(|read| read.matches(&cassie.midge, database))
    {
        return Ok(None);
    }
    let (schema, _schema_memory) = cassie
        .catalog
        .clone_schema_with_controls(selection.collection, controls)?;
    let Some(schema) = schema else {
        return Ok(None);
    };
    if !selection.schema_compatible(&schema) {
        return Ok(None);
    }
    // Cover the projected field directory, decoder normalization and short
    // descriptor/name scratch while opening each cursor and building output.
    let names = selection
        .fields()
        .into_iter()
        .try_fold(0, |bytes, name| add(bytes, name.len()))?;
    let output = plan
        .projection
        .iter()
        .try_fold(0, |bytes, item| match item {
            SelectItem::WindowFunction {
                alias: Some(alias), ..
            } => add(bytes, alias.len()),
            _ => Ok(bytes),
        })?;
    let _scratch = controls.reserve_query_memory(add(
        1024 + 4 * size_of::<ColumnMeta>(),
        add(mul(64, names)?, mul(2, output)?)?,
    )?)?;
    let source = PageSource {
        cassie,
        session,
        controls,
        selection,
    };
    let Some(mut rows) = collect_rows(&source)? else {
        return Ok(None);
    };
    evaluate_frames(&mut rows.values, &source.selection.frames, controls)?;
    let columns = crate::executor::aggregate::columns_from_projection(
        &plan.projection,
        Some(&schema),
        user_functions,
    );
    let result = build_result(controls, &columns, &rows.values)?;
    controls.check_interruption()?;
    relational_diagnostics::publish("window", "bounded_projected_rows");
    relational_diagnostics::publish("sort", "bounded_projected_rows");
    Ok(Some(result))
}
