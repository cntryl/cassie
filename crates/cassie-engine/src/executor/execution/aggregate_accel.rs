use super::{
    catalog, projected_read, BatchRow, Cassie, CassieSession, Expr, FunctionMeta, HashMap, HashSet,
    LogicalPlan, QueryError, QuerySource, SelectItem, Value,
};
use crate::catalog::{
    ColumnBatchFieldSummary, ColumnBatchMetadata, ColumnBatchNumericSum, ColumnBatchSegmentMeta,
    IndexMeta,
};
use crate::types::extended::index_key::{compare_stored_values, is_keyed_by_date};
use crate::types::numeric::{i64_to_f64, usize_to_f64};
use crate::types::temporal::{is_canonical_timestamp_text, timestamp_text};
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::adapter::{
    ColumnBatchAggregateDecision, ColumnBatchAggregateSpec, ControlledColumnBatchSummaryDecision,
};

pub(super) fn try_execute_column_batch_aggregate(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
    _params: &[Value],
    _user_functions: &HashMap<String, FunctionMeta>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let QuerySource::Collection(collection) = &plan.source else {
        return Ok(None);
    };
    if session.is_some_and(|session| session.has_collection_changes(collection)) {
        cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    }
    if !eligible_plan(plan) {
        return Ok(None);
    }

    let specs = aggregate_specs(plan);
    if specs.is_empty() {
        if plan.projection.iter().any(|item| {
            matches!(item, SelectItem::Function { function, .. }
                if crate::sql::functions::is_aggregate_function(&function.name))
        }) {
            cassie
                .runtime
                .record_aggregate_acceleration_row_blob_fallback();
        }
        return Ok(None);
    }
    let mut fields = specs
        .iter()
        .filter_map(|spec| spec.field.as_ref())
        .map(|field| crate::sql::ColumnIdentifierPath::reference_field_key(field))
        .collect::<Vec<_>>();
    let encoded_filter = if let Some(filter) = plan.filter.as_ref() {
        let Some(encoded_filter) = projected_read::column_batch_scan_filter(filter, &|field| {
            cassie.catalog.field_type(collection, field)
        }) else {
            return Ok(None);
        };
        for predicate in &encoded_filter.predicates {
            if !fields.iter().any(|field| {
                field == &crate::sql::ColumnIdentifierPath::reference_field_key(&predicate.field)
            }) {
                fields.push(crate::sql::ColumnIdentifierPath::reference_field_key(
                    &predicate.field,
                ));
            }
        }
        Some(encoded_filter)
    } else {
        None
    };
    let Some(index) = covering_column_index(cassie, collection, fields.as_slice()) else {
        cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    };
    if let Some(encoded_filter) = encoded_filter.as_ref() {
        return execute_filtered_aggregate(&FilteredAggregateExecution {
            cassie,
            controls,
            collection,
            fields: fields.as_slice(),
            encoded_filter,
            specs: specs.as_slice(),
        });
    }
    execute_summary_aggregate(
        cassie,
        collection,
        &index,
        specs.as_slice(),
        fields.as_slice(),
        controls,
    )
}

fn execute_summary_aggregate(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    specs: &[AggregateSummarySpec],
    fields: &[String],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if cassie
        .midge
        .column_batch_request_uses_json_fields(collection, fields, None, None)?
    {
        cassie
            .runtime
            .record_column_batch_fallback("typed_summary_requires_rows");
        cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    }
    let column_type = |spec: &AggregateSummarySpec| {
        spec.field
            .as_deref()
            .and_then(|field| cassie.catalog.field_type(collection, field))
    };
    if specs.iter().any(|spec| {
        matches!(spec.function.as_str(), "min" | "max")
            && !column_type(spec).is_some_and(|data_type| stored_form_sorts_as_values(&data_type))
    }) {
        cassie
            .runtime
            .record_column_batch_fallback("typed_summary_requires_rows");
        cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    }
    let controlled = match cassie
        .midge
        .prepare_column_batch_summaries_controlled(
            collection,
            index,
            fields,
            &controls.storage_request(),
        )
        .map_err(QueryError::from)?
    {
        ControlledColumnBatchSummaryDecision::Ready(controlled) => controlled,
        ControlledColumnBatchSummaryDecision::Fallback(reason) => {
            cassie.runtime.record_column_batch_fallback(reason.as_str());
            cassie
                .runtime
                .record_aggregate_acceleration_row_blob_fallback();
            return Ok(None);
        }
    };
    let metadata = *controlled.metadata;
    let _summary_memory = controlled.memory;

    let mut values = Vec::with_capacity(specs.len());
    for spec in specs {
        let dated = column_type(spec).is_some_and(|data_type| is_keyed_by_date(&data_type));
        let value = match aggregate_value(spec, &metadata, dated)? {
            AggregateSummaryValue::Ready(value) if dated => read_date(value),
            AggregateSummaryValue::Ready(value) => value,
            AggregateSummaryValue::Fallback(reason) => {
                cassie.runtime.record_column_batch_fallback(reason);
                cassie
                    .runtime
                    .record_aggregate_acceleration_row_blob_fallback();
                return Ok(None);
            }
        };
        values.push((spec.output_name.as_str().into(), value));
    }
    if cassie
        .midge
        .collection_generation(collection)
        .map_err(|error| QueryError::General(error.to_string()))?
        != metadata.built_generation
    {
        cassie
            .runtime
            .record_column_batch_fallback("generation_mismatch");
        cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    }
    cassie
        .runtime
        .record_aggregate_acceleration(metadata.segments.len());
    Ok(Some(vec![BatchRow::new(values)]))
}

/// A summary holds a timestamp as the text that a column stores. An aggregate
/// over the rows gives the text that a query sees.
fn read_date(value: Value) -> Value {
    match value {
        Value::String(stored) if is_canonical_timestamp_text(&stored) => {
            Value::String(timestamp_text(&stored).unwrap_or(stored))
        }
        value => value,
    }
}

#[derive(Debug)]
struct AggregateSummarySpec {
    function: String,
    field: Option<String>,
    output_name: String,
}

enum AggregateSummaryValue {
    Ready(Value),
    Fallback(&'static str),
}

fn eligible_plan(plan: &LogicalPlan) -> bool {
    plan.command.is_none()
        && plan.ctes.is_empty()
        && plan.group_by.is_empty()
        && plan.having.is_none()
        && plan.order.is_empty()
        && plan.limit_value().is_none()
        && plan.offset_value().unwrap_or(0) == 0
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.set.is_none()
}

struct FilteredAggregateExecution<'a> {
    cassie: &'a Cassie,
    controls: &'a QueryExecutionControls,
    collection: &'a str,
    fields: &'a [String],
    encoded_filter: &'a cassie_storage::adapter::ColumnBatchScanFilter,
    specs: &'a [AggregateSummarySpec],
}

fn execute_filtered_aggregate(
    execution: &FilteredAggregateExecution<'_>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let request_specs = execution
        .specs
        .iter()
        .map(|spec| ColumnBatchAggregateSpec {
            function: spec.function.clone(),
            field: spec.field.clone(),
            output_name: spec.output_name.clone(),
        })
        .collect::<Vec<_>>();
    let decision = execution
        .cassie
        .midge
        .execute_column_batch_aggregates_controlled(
            execution.collection,
            execution.fields,
            Some(execution.encoded_filter),
            request_specs.as_slice(),
            &execution.controls.storage_request(),
        )?;
    let ColumnBatchAggregateDecision::Hit(outcome) = decision else {
        execution
            .cassie
            .runtime
            .record_aggregate_acceleration_row_blob_fallback();
        return Ok(None);
    };
    execution
        .cassie
        .runtime
        .record_direct_aggregate_acceleration();
    execution
        .cassie
        .runtime
        .record_column_batch_aggregate_scan(outcome.selected_rows);
    execution
        .cassie
        .runtime
        .record_aggregate_acceleration(outcome.segments_read);
    Ok(Some(vec![BatchRow::new(outcome.values)]))
}

fn aggregate_specs(plan: &LogicalPlan) -> Vec<AggregateSummarySpec> {
    let mut specs = Vec::new();
    for item in &plan.projection {
        let SelectItem::Function { function, .. } = item else {
            return Vec::new();
        };
        let function_name = function.name.to_ascii_lowercase();
        if function.is_distinct() || function.filter.is_some() || !function.order_by.is_empty() {
            return Vec::new();
        }
        if !matches!(
            function_name.as_str(),
            "count" | "sum" | "avg" | "min" | "max"
        ) {
            return Vec::new();
        }
        let field = match function.args.as_slice() {
            [Expr::Column(name)] if name == "*" && function_name == "count" => None,
            [Expr::Column(name)] if name != "*" => Some(name.clone()),
            _ => return Vec::new(),
        };
        specs.push(AggregateSummarySpec {
            function: function_name,
            field,
            output_name: item.output_name(),
        });
    }
    specs
}

fn covering_column_index(
    cassie: &Cassie,
    collection: &str,
    fields: &[String],
) -> Option<IndexMeta> {
    cassie
        .catalog
        .list_indexes(collection)
        .into_iter()
        .filter(|index| index.kind == catalog::IndexKind::Column)
        .find(|index| {
            let available = index
                .normalized_fields()
                .into_iter()
                .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field))
                .collect::<HashSet<_>>();
            fields.iter().all(|field| {
                available.contains(&crate::sql::ColumnIdentifierPath::reference_field_key(
                    field,
                ))
            }) || fields.is_empty()
        })
}

fn aggregate_value(
    spec: &AggregateSummarySpec,
    metadata: &ColumnBatchMetadata,
    dated: bool,
) -> Result<AggregateSummaryValue, QueryError> {
    match spec.function.as_str() {
        "count" => count_value(spec, metadata).map(AggregateSummaryValue::Ready),
        "sum" => sum_value(spec, metadata).map(|value| {
            value.map_or(
                AggregateSummaryValue::Fallback("numeric_summary_requires_rows"),
                AggregateSummaryValue::Ready,
            )
        }),
        "avg" => avg_value(spec, metadata).map(|value| {
            value.map_or(
                AggregateSummaryValue::Fallback("numeric_summary_requires_rows"),
                AggregateSummaryValue::Ready,
            )
        }),
        "min" => minmax_value(spec, metadata, false, dated).map(|value| {
            value.map_or(
                AggregateSummaryValue::Fallback("typed_summary_requires_rows"),
                AggregateSummaryValue::Ready,
            )
        }),
        "max" => minmax_value(spec, metadata, true, dated).map(|value| {
            value.map_or(
                AggregateSummaryValue::Fallback("typed_summary_requires_rows"),
                AggregateSummaryValue::Ready,
            )
        }),
        _ => Ok(AggregateSummaryValue::Ready(Value::Null)),
    }
}

fn count_value(
    spec: &AggregateSummarySpec,
    metadata: &ColumnBatchMetadata,
) -> Result<Value, QueryError> {
    let count = if let Some(field) = &spec.field {
        metadata
            .segments
            .iter()
            .map(|segment| field_summary(segment, field).map(|summary| summary.non_null_count))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| QueryError::General("missing aggregate summary".to_string()))?
            .into_iter()
            .try_fold(0usize, usize::checked_add)
            .ok_or_else(|| QueryError::General("aggregate row count overflow".to_string()))?
    } else {
        metadata
            .segments
            .iter()
            .map(|segment| segment.row_count)
            .try_fold(0usize, usize::checked_add)
            .ok_or_else(|| QueryError::General("aggregate row count overflow".to_string()))?
    };
    i64::try_from(count)
        .map(Value::Int64)
        .map_err(|_| QueryError::General("aggregate row count overflow".to_string()))
}

fn sum_value(
    spec: &AggregateSummarySpec,
    metadata: &ColumnBatchMetadata,
) -> Result<Option<Value>, QueryError> {
    let field = spec
        .field
        .as_ref()
        .ok_or_else(|| QueryError::General("SUM requires a field".to_string()))?;
    let summaries = field_summaries(metadata, field)?;
    // Native `numeric`/`real` values are not summarized; fold their rows.
    if summaries
        .iter()
        .any(|summary| summary.non_null_count != summary.numeric_count)
    {
        return Ok(None);
    }
    if summaries.iter().all(|summary| summary.numeric_count == 0) {
        return Ok(Some(Value::Null));
    }
    // `sum(int8)` is numeric: a total or prefix beyond i64 is folded exactly
    // from rows instead of being reported as an overflow.
    let Ok(integer_sum) = fold_checked_integer_summaries(&summaries) else {
        return Ok(None);
    };
    if let Some(sum) = integer_sum {
        return Ok(i64::try_from(sum).ok().map(Value::Int64));
    }
    if !floating_summary_fold_is_exact(&summaries) {
        return Ok(None);
    }
    // A float fold that reaches an infinity must be re-derived from rows so
    // the row path decides between an overflow error and an infinite input.
    Ok(merge_float_capable_summaries(&summaries)
        .ok()
        .filter(|value| !matches!(value, Value::Float64(sum) if sum.is_infinite())))
}

fn merge_numeric_sums(
    current: ColumnBatchNumericSum,
    next: &ColumnBatchNumericSum,
) -> Result<ColumnBatchNumericSum, QueryError> {
    use ColumnBatchNumericSum::{Empty, Float, FloatEmpty, Integer, IntegerOverflow};
    match (current, next.clone()) {
        (IntegerOverflow, _) | (_, IntegerOverflow) => Err(QueryError::General(
            "aggregate integer overflow".to_string(),
        )),
        (Empty, next) => Ok(next.clone()),
        (current, Empty) => Ok(current),
        (FloatEmpty, FloatEmpty) => Ok(FloatEmpty),
        (FloatEmpty, Integer(value)) | (Integer(value), FloatEmpty) => Ok(Float(i64_to_f64(value))),
        (FloatEmpty, Float(value)) | (Float(value), FloatEmpty) => Ok(Float(value)),
        (Integer(left), Integer(right)) => left
            .checked_add(right)
            .map(Integer)
            .ok_or_else(|| QueryError::General("aggregate integer overflow".to_string())),
        (Integer(left), Float(right)) => Ok(Float(i64_to_f64(left) + right)),
        (Float(left), Integer(right)) => Ok(Float(left + i64_to_f64(right))),
        (Float(left), Float(right)) => Ok(Float(left + right)),
    }
}

fn avg_value(
    spec: &AggregateSummarySpec,
    metadata: &ColumnBatchMetadata,
) -> Result<Option<Value>, QueryError> {
    let field = spec
        .field
        .as_ref()
        .ok_or_else(|| QueryError::General("AVG requires a field".to_string()))?;
    let summaries = field_summaries(metadata, field)?;
    if summaries
        .iter()
        .any(|summary| summary.non_null_count != summary.numeric_count)
    {
        return Ok(None);
    }
    let mut count = 0usize;
    for summary in &summaries {
        count = count
            .checked_add(summary.numeric_count)
            .ok_or_else(|| QueryError::General("aggregate row count overflow".to_string()))?;
    }
    if count == 0 {
        return Ok(Some(Value::Null));
    }
    if let Some(sum) = fold_exact_f64_integer_summaries(&summaries) {
        // `avg` of integers is an exact `numeric` quotient.
        let total = crate::types::extended::numeric::Numeric::from_i128(sum);
        let count = crate::types::extended::numeric::Numeric::from_i128(
            i128::try_from(count).unwrap_or(i128::MAX),
        );
        return crate::types::extended::numeric::math::divide(&total, &count)
            .map(|mean| Some(Value::Typed(crate::types::typed::TypedValue::Numeric(mean))))
            .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error)));
    }
    if !floating_summary_fold_is_exact(&summaries) {
        return Ok(None);
    }
    let sum: f64 = summaries.iter().filter_map(|summary| summary.avg_sum).sum();
    if sum.is_infinite() {
        return Ok(None);
    }
    Ok(Some(Value::Float64(sum / usize_to_f64(count))))
}

/// Whether the summaries can order the stored values of `data_type`. `numeric`,
/// `real`, enum and `interval` are stored as text, and so are network addresses.
/// Dates and timestamps are text too, but the summaries order them by time.
fn stored_form_sorts_as_values(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Boolean
            | DataType::Name
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
            | DataType::Uuid
            | DataType::Bytea
            | DataType::Date
            | DataType::Timestamp
    )
}

fn minmax_value(
    spec: &AggregateSummarySpec,
    metadata: &ColumnBatchMetadata,
    max: bool,
    dated: bool,
) -> Result<Option<Value>, QueryError> {
    let field = spec
        .field
        .as_ref()
        .ok_or_else(|| QueryError::General("MIN/MAX requires a field".to_string()))?;
    let mut selected: Option<Value> = None;
    for segment in &metadata.segments {
        let Some(summary) = field_summary(segment, field) else {
            return Err(QueryError::General("missing aggregate summary".to_string()));
        };
        let candidate = if max { &summary.max } else { &summary.min };
        let Some(candidate) = candidate.as_ref() else {
            continue;
        };
        if matches!(candidate, Value::Vector(_) | Value::Json(_)) {
            return Ok(None);
        }
        let replace = selected.as_ref().is_none_or(|current| {
            let ordering = compare_stored_values(candidate, current, dated);
            if max {
                ordering.is_gt()
            } else {
                ordering.is_lt()
            }
        });
        if replace {
            selected = Some(candidate.clone());
        }
    }
    Ok(Some(selected.unwrap_or(Value::Null)))
}

fn field_summary<'a>(
    segment: &'a ColumnBatchSegmentMeta,
    field: &str,
) -> Option<&'a ColumnBatchFieldSummary> {
    segment
        .summaries
        .iter()
        .find(|(name, _)| crate::sql::ColumnIdentifierPath::matches_stored_field(field, name))
        .map(|(_, summary)| summary)
}

fn field_summaries<'a>(
    metadata: &'a ColumnBatchMetadata,
    field: &str,
) -> Result<Vec<&'a ColumnBatchFieldSummary>, QueryError> {
    metadata
        .segments
        .iter()
        .map(|segment| {
            field_summary(segment, field)
                .ok_or_else(|| QueryError::General("missing aggregate summary".to_string()))
        })
        .collect()
}

fn fold_checked_integer_summaries(
    summaries: &[&ColumnBatchFieldSummary],
) -> Result<Option<i128>, QueryError> {
    let mut incoming = 0_i128;
    for summary in summaries {
        if summary.numeric_count == 0 {
            if summary.non_null_count > 0 {
                return Ok(None);
            }
            continue;
        }
        if summary.non_null_count != summary.numeric_count {
            return Ok(None);
        }
        let (Some(total), Some(prefix_min), Some(prefix_max)) = (
            summary.integer_total,
            summary.integer_prefix_min,
            summary.integer_prefix_max,
        ) else {
            return Ok(None);
        };
        let minimum = incoming.checked_add(prefix_min);
        let maximum = incoming.checked_add(prefix_max);
        if minimum.is_none_or(|value| value < i128::from(i64::MIN))
            || maximum.is_none_or(|value| value > i128::from(i64::MAX))
        {
            return Err(QueryError::General(
                "aggregate integer overflow".to_string(),
            ));
        }
        incoming = incoming
            .checked_add(total)
            .ok_or_else(|| QueryError::General("aggregate integer overflow".to_string()))?;
    }
    Ok(Some(incoming))
}

fn fold_exact_f64_integer_summaries(summaries: &[&ColumnBatchFieldSummary]) -> Option<i128> {
    const MAX_EXACT_F64_INTEGER: i128 = 1_i128 << 53;
    let mut incoming = 0_i128;
    for summary in summaries {
        if summary.numeric_count == 0 {
            continue;
        }
        let (Some(total), Some(prefix_min), Some(prefix_max)) = (
            summary.integer_total,
            summary.integer_prefix_min,
            summary.integer_prefix_max,
        ) else {
            return None;
        };
        let minimum = incoming.checked_add(prefix_min)?;
        let maximum = incoming.checked_add(prefix_max)?;
        if minimum < -MAX_EXACT_F64_INTEGER || maximum > MAX_EXACT_F64_INTEGER {
            return None;
        }
        incoming = incoming.checked_add(total)?;
    }
    Some(incoming)
}

fn floating_summary_fold_is_exact(summaries: &[&ColumnBatchFieldSummary]) -> bool {
    summaries.len() <= 1
        || summaries.iter().all(|summary| {
            summary.numeric_count <= 1 && summary.non_null_count == summary.numeric_count
        })
}

fn merge_float_capable_summaries(
    summaries: &[&ColumnBatchFieldSummary],
) -> Result<Value, QueryError> {
    let mut sum = ColumnBatchNumericSum::Empty;
    for summary in summaries {
        sum = merge_numeric_sums(sum, &summary.sum)?;
    }
    match sum {
        ColumnBatchNumericSum::Empty | ColumnBatchNumericSum::FloatEmpty => Ok(Value::Null),
        ColumnBatchNumericSum::Integer(sum) => Ok(Value::Int64(sum)),
        ColumnBatchNumericSum::Float(sum) => Ok(Value::Float64(sum)),
        ColumnBatchNumericSum::IntegerOverflow => Err(QueryError::General(
            "aggregate integer overflow".to_string(),
        )),
    }
}
