use super::{
    batch, catalog, check_timeout, filter, projection, sort, BatchRow, BinaryOp, Cassie,
    CassieSession, CollectionSchema, DataType, Expr, FunctionMeta, HashMap, LogicalPlan,
    QueryError, QuerySource, Value,
};
use crate::catalog::CatalogQueryIndexes;
use crate::types::extended::ExtendedType;
use crate::types::TypedValue;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::time_series_indexes::{
    ControlledTimeSeriesDocumentScanOutcome, ControlledTimeSeriesIndexScanOutcome,
    ControlledTimeSeriesIndexScanReport,
};
use cassie_storage::adapter::DocumentRef;
use cassie_storage::adapter::QueryStorageRequest;
use time::Duration as TimeDuration;

#[path = "time_series_read/memory.rs"]
mod memory;
mod range;
#[cfg(test)]
mod sort_tests;
use range::{RangeColumn, TimestampRange};

/// The entries of the first read of a page in time order, unless the page has
/// more rows.
const FIRST_PAGE_ENTRIES: usize = 128;
/// How much wider the second read is. The third is of the whole range.
const WIDER_PAGE_FACTOR: usize = 8;

pub(super) fn try_execute_time_series_read(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    check_timeout(controls)?;
    let Some(spec) = super::projected_read::projected_filtered_read_spec(plan) else {
        return Ok(None);
    };
    let Some(index) = selected_time_series_index(cassie, plan) else {
        return Ok(None);
    };
    if session.is_some_and(|session| session.has_collection_changes(&spec.collection)) {
        cassie
            .runtime
            .record_time_series_fallback("session-changes");
        return Ok(None);
    }
    if plan.filter.is_none() {
        cassie
            .runtime
            .record_time_series_fallback("missing-range-filter");
        return Ok(None);
    }

    let timestamp_field = index.primary_field();
    let scan_fields = scan_fields_with_index_fields(&spec.scan_fields, &index);

    let schema = cassie.catalog.get_schema(&spec.collection);
    if plan
        .filter
        .as_ref()
        .is_some_and(|filter| equates_invalid_text(filter, params, schema.as_ref()))
    {
        cassie
            .runtime
            .record_time_series_fallback("invalid-parameter");
        return Ok(None);
    }
    let range = time_series_range(
        plan.filter.as_ref(),
        &timestamp_field,
        params,
        schema.as_ref(),
    );
    let partition_key = partition_key_from_filter(
        plan.filter.as_ref(),
        index.options.get("partition_by").map(String::as_str),
        params,
        schema.as_ref(),
    );
    let (lower_bucket_seconds, upper_bucket_seconds) =
        time_series_bucket_width(&index).map_or((None, None), |width| range.bucket_bounds(width));
    let scan_request = TimeSeriesScanRequest {
        collection: &spec.collection,
        scan_fields: &scan_fields,
        index: &index,
        range: &range,
        partition_key: partition_key.as_deref(),
        lower_bucket_seconds,
        upper_bucket_seconds,
    };
    let context = TimeSeriesExecutionContext {
        cassie,
        session,
        plan,
        user_functions,
        params,
        controls,
        timestamp_field: &timestamp_field,
        scan_fields: &scan_fields,
        index: &index,
        schema: schema.as_ref(),
    };
    let mut discarded = (0, 0);
    for max_entries in page_reads(&context) {
        let Some(mut selected) =
            time_series_documents(cassie, &scan_request, max_entries, controls)?
        else {
            return Ok(None);
        };
        selected.index_entries_scanned += discarded.0;
        selected.row_point_fetches += discarded.1;
        discarded = (selected.index_entries_scanned, selected.row_point_fetches);
        match execute_time_series_rows(selected, &context) {
            // The page needs rows from further on in the range.
            Ok(None) => {}
            // The entries fit in the query memory but their rows do not.
            Err(
                QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(_))
                | QueryError::SortRunWorkspaceRefused(_),
            ) => return Ok(None),
            result => return result,
        }
    }
    Ok(None)
}

/// How many index entries to read before the rows are tried as an answer. The
/// last read is of the whole range. The others are for a page in time order,
/// which the start of the range decides once enough of its rows match.
fn page_reads(context: &TimeSeriesExecutionContext<'_>) -> Vec<Option<usize>> {
    let start = page_rows(context).map(|rows| rows.max(FIRST_PAGE_ENTRIES));
    let wider = start.and_then(|entries| entries.checked_mul(WIDER_PAGE_FACTOR));
    [start, wider]
        .into_iter()
        .flatten()
        .map(Some)
        .chain([None])
        .collect()
}

/// The matching rows that decide the page of a query in time order. `None`
/// when the order is another one, or when evaluating the filter twice shows.
fn page_rows(context: &TimeSeriesExecutionContext<'_>) -> Option<usize> {
    let plan = context.plan;
    let (offset, limit) = batch_window(plan)?;
    let first = plan.order.first()?;
    let Expr::Column(column) = &first.expr else {
        return None;
    };
    let is_in_time_order = first.position.is_none()
        && matches!(first.direction, crate::sql::ast::SortDirection::Asc)
        && crate::sql::ColumnIdentifierPath::matches_stored_field(column, context.timestamp_field)
        && partition_column_type(column, context.schema).is_some_and(|data_type| {
            matches!(
                data_type.flattened(),
                DataType::Timestamp
                    | DataType::Extended(
                        ExtendedType::Timestamp { .. } | ExtendedType::TimestampTz { .. }
                    )
            )
        })
        && !super::order_alias_shadow::order_alias_shadows_source(context.cassie, plan)
        && !super::volatile_plan_inspection::evaluates_volatile(plan, &context.cassie.catalog);
    is_in_time_order.then(|| offset.checked_add(limit?))?
}

/// The timestamps that the filter allows. Open when the schema does not name
/// the column.
fn time_series_range(
    filter: Option<&Expr>,
    field: &str,
    params: &[Value],
    schema: Option<&CollectionSchema>,
) -> TimestampRange {
    let column = schema.and_then(|schema| {
        schema.fields.iter().find(|candidate| {
            crate::sql::ColumnIdentifierPath::matches_stored_field(field, &candidate.name)
        })
    });
    filter.zip(column).map_or_default(|(filter, column)| {
        let column = RangeColumn {
            field,
            data_type: &column.data_type,
            params,
        };
        TimestampRange::from_filter(filter, &column)
    })
}

struct TimeSeriesExecutionContext<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    plan: &'a LogicalPlan,
    user_functions: &'a HashMap<String, FunctionMeta>,
    params: &'a [Value],
    controls: &'a QueryExecutionControls,
    timestamp_field: &'a str,
    scan_fields: &'a [String],
    index: &'a catalog::IndexMeta,
    schema: Option<&'a CollectionSchema>,
}

/// The rows of the query, or `None` when `selected` holds only the start of the
/// range and too few of its rows match.
fn execute_time_series_rows(
    selected: TimeSeriesDocuments,
    context: &TimeSeriesExecutionContext<'_>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let TimeSeriesDocuments {
        mut documents,
        index_entries_scanned,
        row_point_fetches,
        decides_range,
        total_buckets,
        memory: source_memory,
    } = selected;
    check_timeout(context.controls)?;
    sort_time_series_documents(&mut documents, context.timestamp_field);
    let accounted = memory::document_batches(
        documents,
        context.scan_fields,
        context.schema,
        context.controls,
    )?;
    let mut batches = accounted.batches;
    batch::settle(context.controls, &mut batches, Some(accounted.memory))?;
    drop(source_memory);
    let before_filter_buckets =
        count_batch_row_buckets(&batches, context.timestamp_field, context.index);
    batches = filter_time_series_batches(batches, context)?;
    if !decides_range
        && page_rows(context).is_none_or(|rows| batches.iter().map(Vec::len).sum::<usize>() < rows)
    {
        return Ok(None);
    }
    let (scanned_buckets, skipped_buckets) = time_series_bucket_metrics(
        &batches,
        context.timestamp_field,
        context.index,
        total_buckets,
        before_filter_buckets,
    );
    if !context.plan.order.is_empty() {
        let eval = sort::EvalInput {
            order: &context.plan.order,
            projection: &context.plan.projection,
            params: context.params,
            search_context: None,
            user_functions: context.user_functions,
            session: context.session,
        };
        batches = sort::sort_batches_with_controls(batches, &eval, context.controls)?;
    }
    let mut output_memory = super::projection_handoff::ProjectionOutputMemory::admit(
        context.controls,
        context.session,
        &batches,
        &context.plan.projection,
    )?;
    batches = output_memory.project(context.controls, batches, |batches, charge| {
        projection::project_batches_charging(
            batches,
            &context.plan.projection,
            &crate::executor::filter::evaluation::ProjectionValueContext {
                params: context.params,
                search: None,
                functions: context.user_functions,
                session: context.session,
                resolver: None,
            },
            charge,
        )
    })?;
    output_memory.settle(context.controls, &mut batches)?;
    if let Some((offset, limit)) = batch_window(context.plan) {
        let directory = memory::directory(&batches, context.controls)?;
        batches = batch::slice_batches(batches, offset, limit);
        drop(directory);
        super::settle_batches(context.controls, &mut batches)?;
    }
    finish_time_series_rows(
        batches,
        context,
        &TimeSeriesReadMetrics {
            scanned_buckets,
            skipped_buckets,
            index_entries_scanned,
            row_point_fetches,
        },
    )
}

struct TimeSeriesReadMetrics {
    scanned_buckets: usize,
    skipped_buckets: usize,
    index_entries_scanned: usize,
    row_point_fetches: usize,
}

fn finish_time_series_rows(
    batches: Vec<batch::Batch>,
    context: &TimeSeriesExecutionContext<'_>,
    metrics: &TimeSeriesReadMetrics,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let rows = memory::finalize_batches(batches, context.controls)?;
    context
        .cassie
        .runtime
        .record_time_series_bucket_native_hit();
    context.cassie.runtime.record_time_series_scan(
        &context.index.name,
        rows.len(),
        metrics.scanned_buckets,
        metrics.skipped_buckets,
        metrics.index_entries_scanned,
        metrics.row_point_fetches,
    );
    Ok(Some(rows))
}

/// Orders candidates by the instant of their timestamp then row id. Each sort
/// key is extracted once per document: a comparator that re-reads the payload
/// field would parse the column path on every comparison of an `n log n` sort.
fn sort_time_series_documents(documents: &mut Vec<DocumentRef>, timestamp_field: &str) {
    let mut keyed = std::mem::take(documents)
        .into_iter()
        .map(|document| {
            (
                payload_field(&document.payload, timestamp_field)
                    .and_then(serde_json::Value::as_str)
                    .and_then(crate::types::temporal::timestamp_instant),
                document,
            )
        })
        .collect::<Vec<_>>();
    keyed.sort_unstable_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.id.cmp(&right.1.id))
    });
    documents.extend(keyed.into_iter().map(|(_, document)| document));
}

fn filter_time_series_batches(
    batches: Vec<batch::Batch>,
    context: &TimeSeriesExecutionContext<'_>,
) -> Result<Vec<batch::Batch>, QueryError> {
    let Some(filter_expr) = &context.plan.filter else {
        return Ok(batches);
    };
    let directory = memory::directory(&batches, context.controls)?;
    let mut batches = filter::filter_batches(
        batches,
        filter_expr,
        context.params,
        None,
        context.user_functions,
        context.session,
        context.controls,
    )?;
    drop(directory);
    super::settle_batches(context.controls, &mut batches)?;
    Ok(batches)
}

fn scan_fields_with_index_fields(
    scan_fields: &[String],
    index: &catalog::IndexMeta,
) -> Vec<String> {
    let mut fields = scan_fields.to_vec();
    let mut required_fields = vec![index.primary_field()];
    if let Some(partition_fields) = index.options.get("partition_by") {
        required_fields.extend(
            partition_fields
                .split(',')
                .map(str::trim)
                .filter(|field| !field.is_empty())
                .map(str::to_owned),
        );
    }
    for required_field in required_fields {
        if !fields.iter().any(|field| {
            crate::sql::ColumnIdentifierPath::matches_stored_field(field, &required_field)
        }) {
            fields.push(required_field);
        }
    }
    fields
}

fn time_series_bucket_metrics(
    batches: &[batch::Batch],
    timestamp_field: &str,
    index: &catalog::IndexMeta,
    total_buckets: usize,
    before_filter_buckets: usize,
) -> (usize, usize) {
    let scanned_buckets = count_batch_row_buckets(batches, timestamp_field, index);
    let skipped_buckets = total_buckets
        .max(before_filter_buckets)
        .saturating_sub(scanned_buckets);
    (scanned_buckets, skipped_buckets)
}

struct TimeSeriesScanRequest<'a> {
    collection: &'a str,
    scan_fields: &'a [String],
    index: &'a catalog::IndexMeta,
    range: &'a TimestampRange,
    partition_key: Option<&'a str>,
    lower_bucket_seconds: Option<i64>,
    upper_bucket_seconds: Option<i64>,
}

struct TimeSeriesDocuments {
    documents: Vec<DocumentRef>,
    index_entries_scanned: usize,
    row_point_fetches: usize,
    /// Whether no row of the range is left out.
    decides_range: bool,
    /// The buckets of the index that the request could have read.
    total_buckets: usize,
    memory: Vec<cassie_core::request::RequestMemoryReservation>,
}

/// The rows the query selects from, through the index. `None` leaves the query
/// to the row paths, as if there were no index: when the index is not in use,
/// or when reading through it does not fit in the query memory. The row paths
/// hold no more rows than they need.
fn time_series_documents(
    cassie: &Cassie,
    request: &TimeSeriesScanRequest<'_>,
    max_entries: Option<usize>,
    controls: &QueryExecutionControls,
) -> Result<Option<TimeSeriesDocuments>, QueryError> {
    let reason = match cassie
        .midge
        .scan_time_series_index_controlled(
            request.index,
            request.partition_key,
            request.lower_bucket_seconds,
            request.upper_bucket_seconds,
            max_entries,
            &controls.storage_request(),
        )
        .map_err(cassie_runtime::CassieError::from)
    {
        Ok(ControlledTimeSeriesIndexScanOutcome::Native(report)) => {
            return indexed_documents(cassie, request, controls, report);
        }
        Ok(ControlledTimeSeriesIndexScanOutcome::Fallback(reason)) => reason,
        Err(cassie_runtime::CassieError::ResourceLimit(_)) => return Ok(None),
        Err(error) => index_error_reason(error)?,
    };
    cassie.runtime.record_time_series_fallback(reason);
    Ok(None)
}

/// The rows of the entries that the index returned.
fn indexed_documents(
    cassie: &Cassie,
    request: &TimeSeriesScanRequest<'_>,
    controls: &QueryExecutionControls,
    report: ControlledTimeSeriesIndexScanReport,
) -> Result<Option<TimeSeriesDocuments>, QueryError> {
    let total_buckets =
        hit_bucket_count(report.hits.as_slice()).saturating_add(report.buckets_left_out);
    let decides_range = report.is_complete
        || report
            .hits
            .last()
            .is_some_and(|last| request.range.ends_before(last.instant));
    let hits = request.range.prune(report.hits);
    if hits.is_empty() {
        return Ok(Some(TimeSeriesDocuments {
            documents: Vec::new(),
            index_entries_scanned: report.entries_scanned,
            row_point_fetches: 0,
            decides_range,
            total_buckets,
            memory: report.memory,
        }));
    }
    let documents = match cassie
        .midge
        .scan_time_series_hit_documents_controlled(
            request.index,
            &hits,
            request.scan_fields,
            &controls.storage_request(),
        )
        .map_err(cassie_runtime::CassieError::from)
    {
        Ok(documents) => documents,
        Err(cassie_runtime::CassieError::ResourceLimit(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let reason = match documents {
        ControlledTimeSeriesDocumentScanOutcome::Native(documents)
            if cassie
                .midge
                .collection_generation(request.collection)
                .map_err(QueryError::from)?
                == report.generation =>
        {
            let mut memory = report.memory;
            memory.push(documents.memory);
            return Ok(Some(TimeSeriesDocuments {
                documents: documents.documents,
                index_entries_scanned: report.entries_scanned,
                row_point_fetches: hits.len(),
                decides_range,
                total_buckets,
                memory,
            }));
        }
        ControlledTimeSeriesDocumentScanOutcome::Native(_) => "stale-bucket-metadata",
        ControlledTimeSeriesDocumentScanOutcome::Fallback(reason) => reason,
    };
    cassie.runtime.record_time_series_fallback(reason);
    Ok(None)
}

/// Why the rows are read after the index could not be.
pub(super) fn index_error_reason(
    error: cassie_runtime::CassieError,
) -> Result<&'static str, QueryError> {
    match error {
        cassie_runtime::CassieError::QueryCanceled
        | cassie_runtime::CassieError::DeadlineExceeded
        | cassie_runtime::CassieError::RestDeadlineExceeded => Err(QueryError::from(error)),
        cassie_runtime::CassieError::Unsupported(_) => Ok("unsupported-bucket-width"),
        _ => Ok("corrupt-bucket-metadata"),
    }
}

fn batch_window(plan: &LogicalPlan) -> Option<(usize, Option<usize>)> {
    let offset = plan
        .offset_value()
        .and_then(non_negative_usize)
        .unwrap_or_default();
    let limit = plan.limit_value().and_then(non_negative_usize);
    (offset > 0 || limit.is_some()).then_some((offset, limit))
}

fn time_series_bucket_width(index: &catalog::IndexMeta) -> Option<i64> {
    let mut parts = index.options.get("bucket_width")?.split_whitespace();
    let amount = parts.next()?.parse::<i64>().ok()?;
    let unit = parts.next()?.to_ascii_lowercase();
    if amount <= 0 || parts.next().is_some() {
        return None;
    }
    let duration = match unit.as_str() {
        "minute" | "minutes" => TimeDuration::minutes(amount),
        "hour" | "hours" => TimeDuration::hours(amount),
        "day" | "days" => TimeDuration::days(amount),
        _ => return None,
    };
    Some(duration.whole_seconds())
}

fn partition_key_from_filter(
    filter: Option<&Expr>,
    partition_by: Option<&str>,
    params: &[Value],
    schema: Option<&CollectionSchema>,
) -> Option<String> {
    let fields = partition_by?
        .split(',')
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    if fields.is_empty() {
        return None;
    }
    let mut values = vec![None; fields.len()];
    collect_partition_equalities(filter?, &fields, &mut values, params, schema);
    values
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .filter(|values| {
            // Legacy keys cannot distinguish an embedded separator or text
            // "null" from a boundary or SQL NULL. Scan the timestamp buckets
            // across partitions and let the authoritative filter distinguish them.
            values
                .iter()
                .all(|value| value != "null" && !value.contains('\u{1f}'))
        })
        .map(|values| values.join("\u{1f}"))
}

fn collect_partition_equalities(
    expr: &Expr,
    fields: &[&str],
    values: &mut [Option<String>],
    params: &[Value],
    schema: Option<&CollectionSchema>,
) {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_partition_equalities(left, fields, values, params, schema);
            collect_partition_equalities(right, fields, values, params, schema);
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            let ((Expr::Column(column), constant) | (constant, Expr::Column(column))) =
                (left.as_ref(), right.as_ref())
            else {
                return;
            };
            let data_type = partition_column_type(column, schema);
            if let Some(value) = partition_literal(constant, params, data_type) {
                set_partition_value(column, value, fields, values, data_type);
            }
        }
        _ => {}
    }
}

fn set_partition_value(
    column: &str,
    value: String,
    fields: &[&str],
    values: &mut [Option<String>],
    data_type: Option<&DataType>,
) {
    if let Some(position) = fields
        .iter()
        .position(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(column, field))
    {
        values[position] = match data_type {
            Some(DataType::Float) => value
                .parse::<f64>()
                .ok()
                // SQL equates both signed zeros. Existing membership keys retain
                // their stored spelling, so zero cannot narrow to one partition.
                .filter(|value| *value != 0.0)
                .and_then(serde_json::Number::from_f64)
                .map(|number| number.to_string()),
            Some(DataType::SmallInt | DataType::Int | DataType::BigInt) => {
                value.parse::<i64>().ok().map(|value| value.to_string())
            }
            Some(
                DataType::Text
                | DataType::Char { .. }
                | DataType::Varchar { .. }
                | DataType::Boolean
                | DataType::Uuid
                | DataType::Bytea
                | DataType::Date
                | DataType::Time
                | DataType::Timestamp,
            ) => Some(value),
            // Equal values of the other types can be stored with several
            // spellings, such as the NUMERIC values 1 and 1.0. Membership keys
            // keep the stored spelling, so no single partition holds them all.
            _ => None,
        };
    }
}

fn partition_column_type<'a>(
    column: &str,
    schema: Option<&'a CollectionSchema>,
) -> Option<&'a DataType> {
    schema?
        .fields
        .iter()
        .find(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(column, &field.name))
        .map(|field| &field.data_type)
}

fn partition_literal(expr: &Expr, params: &[Value], column: Option<&DataType>) -> Option<String> {
    match expr {
        // A cast from CHAR drops the trailing blanks of its operand.
        Expr::Cast {
            expr,
            data_type,
            source_type:
                None | Some(DataType::Text | DataType::SmallInt | DataType::Int | DataType::BigInt),
            ..
        } => unchanged_by_cast(expr, params, data_type, column?),
        Expr::StringLiteral(value) => Some(value.clone()),
        Expr::NumberLiteral(value) => Some(value.to_string()),
        Expr::IntegerLiteral(value) => Some(value.to_string()),
        Expr::BoolLiteral(value) => Some(value.to_string()),
        Expr::Null => Some("null".to_string()),
        Expr::Param(index) => match params.get(*index)? {
            Value::Typed(value) if !shares_spelling(value, column?) => None,
            value => value_text(value),
        },
        _ => None,
    }
}

/// Whether the filter compares a column with a text parameter that is no value
/// of it. The filter reports that for the rows it sees, so the index must not
/// leave any of them out.
fn equates_invalid_text(
    filter: &Expr,
    params: &[Value],
    schema: Option<&CollectionSchema>,
) -> bool {
    match filter {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            equates_invalid_text(left, params, schema)
                || equates_invalid_text(right, params, schema)
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => match (left.as_ref(), right.as_ref()) {
            (Expr::Column(column), Expr::Param(index))
            | (Expr::Param(index), Expr::Column(column)) => {
                matches!(params.get(*index), Some(Value::String(text))
                    if !is_temporal_value(text, partition_column_type(column, schema)))
            }
            _ => false,
        },
        _ => false,
    }
}

/// Whether `text` is a value of a DATE, TIME or TIMESTAMP column. Any text is
/// one for the other types here.
fn is_temporal_value(text: &str, column: Option<&DataType>) -> bool {
    match column {
        Some(DataType::Date) => crate::types::temporal::parse_date(text).is_ok(),
        Some(DataType::Time) => crate::types::temporal::parse_time(text).is_ok(),
        Some(DataType::Timestamp) => crate::types::temporal::parse_timestamp(text).is_ok(),
        _ => true,
    }
}

/// Whether a parameter spells a value as the column stores it. The client may
/// declare a parameter with another type than the column has.
fn shares_spelling(value: &TypedValue, column: &DataType) -> bool {
    matches!(
        (value, column),
        (TypedValue::Date(_), DataType::Date)
            | (TypedValue::Time(_), DataType::Time)
            | (TypedValue::Timestamp(_), DataType::Timestamp)
            | (
                TypedValue::Numeric(_),
                DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
            )
    )
}

/// The constant under a cast that leaves it as it is. `EXECUTE` casts each
/// argument to the declared type of its parameter. Any other cast can name
/// another partition than its operand does.
fn unchanged_by_cast(
    operand: &Expr,
    params: &[Value],
    target: &DataType,
    column: &DataType,
) -> Option<String> {
    let param = match operand {
        Expr::Param(index) => params.get(*index),
        _ => None,
    };
    match (column, target) {
        (DataType::Text, DataType::Text) => match (operand, param) {
            (Expr::StringLiteral(value), _) | (_, Some(Value::String(value))) => {
                Some(value.clone())
            }
            _ => None,
        },
        (
            DataType::SmallInt | DataType::Int | DataType::BigInt,
            DataType::SmallInt | DataType::Int | DataType::BigInt,
        ) => {
            let value = match (operand, param) {
                (Expr::IntegerLiteral(value), _) | (_, Some(Value::Int64(value))) => *value,
                _ => return None,
            };
            let fits = match target {
                DataType::SmallInt => i16::try_from(value).is_ok(),
                DataType::Int => i32::try_from(value).is_ok(),
                _ => true,
            };
            fits.then(|| value.to_string())
        }
        _ => None,
    }
}

fn non_negative_usize(value: i64) -> Option<usize> {
    usize::try_from(value.max(0)).ok()
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Int64(value) => Some(value.to_string()),
        Value::Float64(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Null => Some("null".to_string()),
        Value::Typed(value) => {
            crate::types::extended::temporal_legacy_text(value).or_else(|| Some(value.text()))
        }
        Value::Json(_) | Value::Vector(_) | Value::Array(_) => None,
    }
}

fn hit_bucket_count(
    hits: &[cassie_storage::adapter::time_series_indexes::TimeSeriesIndexScanHit],
) -> usize {
    hits.iter()
        .map(|hit| hit.bucket_key.as_str())
        .fold((None, 0usize), |(previous, count), bucket| {
            if previous == Some(bucket) {
                (previous, count)
            } else {
                (Some(bucket), count.saturating_add(1))
            }
        })
        .1
}

fn selected_time_series_index(cassie: &Cassie, plan: &LogicalPlan) -> Option<catalog::IndexMeta> {
    let QuerySource::Collection(collection) = &plan.source else {
        return None;
    };
    let indexes = cassie.catalog.list_query_indexes(collection);
    let cardinality_stats =
        std::collections::HashMap::<String, crate::catalog::CollectionCardinalityStats>::new();
    let physical: crate::planner::physical::PhysicalPlan =
        cassie_planner::physical::build_with_indexes_and_not_null_fields(
            plan.clone(),
            &indexes,
            &cassie.catalog.not_null_fields(collection),
            &cardinality_stats,
        );
    let selected = physical.read.selected_index?;
    indexes
        .iter()
        .find(|index| index.name == selected && index.kind == catalog::IndexKind::TimeSeries)
        .cloned()
}

fn payload_field<'a>(payload: &'a serde_json::Value, field: &str) -> Option<&'a serde_json::Value> {
    crate::executor::scan::projected_field_value(payload.as_object()?, field)
}

/// The runs of rows whose timestamps share an hour or a day, as the width of
/// the index has it.
fn count_batch_row_buckets(
    batches: &[batch::Batch],
    timestamp_field: &str,
    index: &catalog::IndexMeta,
) -> usize {
    let unit = bucket_unit_micros(index);
    batches
        .iter()
        .flatten()
        .filter_map(|row| match row.get(timestamp_field)? {
            Value::Typed(TypedValue::Timestamp(micros) | TypedValue::TimestampTz(micros)) => {
                Some(micros.div_euclid(unit))
            }
            _ => None,
        })
        .fold((None, 0usize), |(previous, count), bucket| {
            if previous == Some(bucket) {
                (previous, count)
            } else {
                (Some(bucket), count.saturating_add(1))
            }
        })
        .1
}

fn bucket_unit_micros(index: &catalog::IndexMeta) -> i64 {
    let names = |units: [&str; 2]| {
        index.options.get("bucket_width").is_some_and(|width| {
            width
                .split_whitespace()
                .any(|part| units.iter().any(|unit| part.eq_ignore_ascii_case(unit)))
        })
    };
    if names(["hour", "hours"]) {
        3_600_000_000
    } else if names(["day", "days"]) {
        86_400_000_000
    } else {
        1
    }
}
