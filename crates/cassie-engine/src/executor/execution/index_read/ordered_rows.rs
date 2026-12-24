//! The first rows, in the order of an index, that pass a filter.
//!
//! `ORDER BY k LIMIT n` needs only the first `n` rows that the filter accepts.
//! An index on `k` leads to them without reading the rest of the table, also
//! when the filter has conditions that no index covers.

use cassie_storage::adapter::{NamedRows, QueryStorageRequest, RowTraversal, StagedIndexRows};
use std::collections::BTreeSet;
use std::sync::Arc;

use super::candidates::{rows_of, CandidateSearch, Condition, SearchedIndex};
use super::{
    projected_read::ProjectedFilteredReadSpec, selected_scalar_spec, Expr, IndexChoice, IndexMeta,
    IndexUse, LogicalPlan, QueryError, ScalarIndexNullKeys, ScalarIndexPlanPath,
    ScalarIndexPredicateResolution, ScalarIndexScanRequest, SelectItem, Value,
};
use crate::executor::batch::BatchRow;
use crate::executor::execution::plan_inspection::SearchFields;
use crate::executor::execution::scalar_equality_probe::ControlledScalarCandidates;
use crate::executor::{filter::ControlledFilter, scan};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::ROW_IDENTITY_COLUMN;
use crate::types::semantic::SemanticValue;
use cassie_planner::physical::conditions_on_index;

mod cursor;
use cursor::Cursor;

/// The rows that are read together at first. More are read each time.
const FIRST_ROWS: usize = 32;

/// Looking for rows ends after this part of the rows that are worth fetching
/// when none has passed yet.
const PATIENCE: usize = 4;

/// A scan in the order that a plan asks for.
struct OrderedScan<'a> {
    searched: &'a SearchedIndex<'a>,
    /// The matching part of the boundary's tie, before the strict range.
    ties: Option<ScalarIndexScanRequest>,
    request: ScalarIndexScanRequest,
    /// Whether the index has every row that its bounds allow.
    has_every_row: bool,
    /// How many of the `ORDER BY` columns the index sorts by.
    columns: usize,
    /// Whether it gives rows that the order does not tell apart in the order of
    /// the table, as sorting the table does.
    ties_like_the_table: bool,
}

/// A query whose result is its first rows in some order.
pub(super) struct FirstRows<'a> {
    plan: &'a LogicalPlan,
    filter: &'a Expr,
    params: &'a [Value],
    /// The columns that the filter and the order read.
    fields: Vec<String>,
    pub(super) needed: usize,
}

impl<'a> FirstRows<'a> {
    /// `None` when the result can depend on other rows than the first ones.
    pub(super) fn of(
        search: &CandidateSearch<'_>,
        plan: &'a LogicalPlan,
        filter: &'a Expr,
        params: &'a [Value],
    ) -> Option<Self> {
        let count = |value: Option<i64>| usize::try_from(value?.max(0)).ok();
        let needed = count(plan.limit_value())?
            .checked_add(count(Some(plan.offset_value().unwrap_or(0)))?)?;
        let is_first_rows = needed > 0
            && !plan.order.is_empty()
            && !plan.distinct
            && plan.distinct_on.is_empty()
            && plan.set.is_none()
            && plan.group_by.is_empty()
            && plan.having.is_none()
            && !crate::sql::functions::projection_or_order_has_aggregate(
                &plan.projection,
                &plan.order,
            )
            && plan.projection.iter().all(gives_one_value)
            && plan
                .order
                .iter()
                .all(|order| orders_by_a_stored_column(plan, &order.expr))
            && is_repeatable(filter)
            && !uses_search(plan, params);
        let mut fields = Vec::new();
        collect_columns(filter, &mut fields);
        for order in &plan.order {
            collect_columns(&order.expr, &mut fields);
        }
        let is_stored = |field: &String| {
            search
                .cassie
                .catalog
                .field_type(search.table, field)
                .is_some()
        };
        (is_first_rows && fields.iter().all(is_stored)).then_some(Self {
            plan,
            filter,
            params,
            fields,
            needed,
        })
    }

    /// The columns by which `row` is sorted among the rows of an index that
    /// sorts by the first `columns` of the order.
    fn position(&self, row: &BatchRow, columns: usize) -> Vec<SemanticValue> {
        let order = self.plan.order.iter().take(columns);
        order
            .map(|order| match &order.expr {
                Expr::Column(column) => {
                    let field = ColumnIdentifierPath::reference_field_key(column);
                    SemanticValue::from_value(row.get(&field).unwrap_or(&Value::Null))
                }
                _ => SemanticValue::Null,
            })
            .collect()
    }
}

/// The rows of a scan so far.
struct Progress {
    /// Entries of the index that are not looked up yet, in its order.
    pending: Vec<String>,
    read: usize,
    passing: ControlledScalarCandidates,
    /// Where the last row that the query needs is in the order.
    last_needed: Option<Vec<SemanticValue>>,
    /// How many rows to look up next, or 0 to give up.
    batch: usize,
    is_complete: bool,
}

impl Progress {
    /// As many rows as it should take to find the rest of `needed`, going by
    /// those that passed so far. Gives up when that is more than `most`.
    fn next_batch(&self, needed: usize, most: usize) -> usize {
        let passing = self.passing.ids.len();
        if passing == 0 {
            return (self.read * 2).min((most / PATIENCE).saturating_sub(self.read));
        }
        let expected = self.read.saturating_mul(needed).div_ceil(passing);
        if expected > most {
            return 0;
        }
        let missing = expected.saturating_sub(self.read);
        let batch = missing.saturating_add(missing / 4);
        batch
            .clamp(FIRST_ROWS.max(self.read / 4), FIRST_ROWS.max(self.read * 4))
            .min(most.saturating_sub(self.read))
    }
}

impl CandidateSearch<'_> {
    /// Avoid probing an entire tenant before a cursor whose two ranges already
    /// give the result in order. Other queries still prefer a small candidate
    /// set when one is available.
    pub(super) fn first_rows(
        &self,
        query: &FirstRows<'_>,
        conditions: &[Condition<'_>],
        few: usize,
    ) -> Result<Option<ControlledScalarCandidates>, QueryError> {
        self.controls.begin_ordered_page();
        let most = self.most.max(FIRST_ROWS * PATIENCE);
        let ordered =
            if query.needed <= most && scan::uses_controlled_row_scan(self.cassie, self.table) {
                self.ordered_scan(query, conditions)?
            } else {
                None
            };
        if ordered.as_ref().is_none_or(|scan| scan.ties.is_none()) {
            if let Some(rows) = self.rows_of_all(conditions, &[], few)?.rows() {
                self.controls
                    .record_page_path("index_candidates", rows.ids.len(), "none");
                return Ok(Some(rows));
            }
        }
        let Some(scan) = ordered else { return Ok(None) };
        match self.walk(query, &scan, most) {
            Err(QueryError::Cassie(cassie_runtime::CassieError::ResourceLimit(_))) => {
                self.controls.check_interruption()?;
                self.controls
                    .record_page_path("collection_scan", 0, "ordered_memory_limit");
                Ok(None)
            }
            result => result,
        }
    }

    /// The name of the index that can lead to the first rows of `query`.
    pub(super) fn ordered_index(
        &self,
        query: &FirstRows<'_>,
        conditions: &[Condition<'_>],
    ) -> Result<Option<String>, QueryError> {
        let scan = self.ordered_scan(query, conditions)?;
        Ok(scan.map(|scan| scan.searched.index.name.clone()))
    }

    /// The most promising scan of an index in the order of `query`: it sorts by
    /// the most columns and starts at the most equal ones.
    fn ordered_scan(
        &self,
        query: &FirstRows<'_>,
        conditions: &[Condition<'_>],
    ) -> Result<Option<OrderedScan<'_>>, QueryError> {
        let not_null_fields = self.not_null_fields_given(conditions);
        let cursor = Cursor::find(self, conditions);
        let mut best: Option<OrderedScan<'_>> = None;
        for searched in &self.indexes {
            let Some(usable) = conditions_on_index(conditions, searched.index) else {
                continue;
            };
            if !searched.index.expressions.is_empty() {
                continue;
            }
            let filter = super::candidates::conjunction(&usable);
            let given = (filter.as_ref(), not_null_fields.as_ref());
            for columns in (1..=query.plan.order.len()).rev() {
                let scan = self.scan_by(query, searched, given, columns)?;
                let Some(mut scan) = scan else { continue };
                if let Some(cursor) = &cursor {
                    cursor.bound(&mut scan);
                }
                let rank = |scan: &OrderedScan<'_>| {
                    (
                        scan.ties.is_some(),
                        scan.request.equality_prefix.len(),
                        scan.columns,
                    )
                };
                if best.as_ref().is_none_or(|best| rank(&scan) > rank(best)) {
                    best = Some(scan);
                }
                break;
            }
        }
        Ok(best)
    }

    /// The scan of `searched` that sorts by the first `columns` of the order.
    fn scan_by<'s>(
        &'s self,
        query: &FirstRows<'_>,
        searched: &'s SearchedIndex<'s>,
        (filter, not_null_fields): (Option<&Expr>, &BTreeSet<String>),
        columns: usize,
    ) -> Result<Option<OrderedScan<'s>>, QueryError> {
        let mut plan = rows_of(self.source.clone(), filter.cloned());
        plan.order = query.plan.order[..columns].to_vec();
        plan.limit.clone_from(&query.plan.limit);
        let choice = IndexChoice {
            index: IndexMeta {
                predicate: None,
                ..searched.index.clone()
            },
            covered: false,
            not_null_fields,
            use_for: IndexUse::Candidates,
        };
        let every_row = ProjectedFilteredReadSpec {
            collection: self.table.to_owned(),
            scan_fields: Vec::new(),
            scan_limit: None,
        };
        let Some(spec) = selected_scalar_spec(self.cassie, every_row, &plan, self.params, choice)?
        else {
            return Ok(None);
        };
        let is_ordered = spec.sort_applied
            && spec.path != ScalarIndexPlanPath::SuffixRangeScan
            && !matches!(
                spec.predicate_resolution,
                ScalarIndexPredicateResolution::Unsatisfiable
            );
        let is_told_apart_by = |field: &String| {
            let field = ColumnIdentifierPath::stored_field_key(field);
            plan.order.iter().any(|order| {
                matches!(&order.expr, Expr::Column(column)
                    if ColumnIdentifierPath::reference_field_key(column) == field)
            })
        };
        let keys = searched.index.normalized_fields();
        let ties_like_the_table = columns == query.plan.order.len()
            && !spec.request.reverse
            && keys
                .iter()
                .skip(spec.request.equality_prefix.len())
                .all(is_told_apart_by);
        Ok(is_ordered.then(|| OrderedScan {
            searched,
            ties: None,
            ties_like_the_table,
            request: ScalarIndexScanRequest {
                limit: None,
                ..spec.request
            },
            has_every_row: spec.null_keys != ScalarIndexNullKeys::SortAfterLimit,
            columns,
        }))
    }

    /// Reads `scan` until it has passed the rows that `query` needs. `None`
    /// when they do not seem to be among its first `most` rows.
    fn walk(
        &self,
        query: &FirstRows<'_>,
        scan: &OrderedScan<'_>,
        most: usize,
    ) -> Result<Option<ControlledScalarCandidates>, QueryError> {
        let (prepared, staged) = self.open(scan.searched)?;
        let mut progress = Progress {
            pending: Vec::new(),
            read: 0,
            passing: ControlledScalarCandidates::default(),
            last_needed: None,
            batch: query.needed.max(FIRST_ROWS).min(most),
            is_complete: false,
        };
        let mut memory = self.controls.reserve_query_memory(0)?;
        for request in scan.ties.iter().chain(std::iter::once(&scan.request)) {
            let mut visited = 0;
            let result = self
                .cassie
                .midge
                .visit_prepared_scalar_index_ids_with_staged(
                    prepared,
                    request,
                    staged.as_ref().map(|staged| staged as &dyn StagedIndexRows),
                    &self.controls.storage_request(),
                    |id| {
                        visited += 1;
                        memory.try_grow(ControlledScalarCandidates::id_bytes(&id))?;
                        progress.pending.push(id);
                        if progress.pending.len() < progress.batch {
                            return Ok(true);
                        }
                        self.look_up(query, scan, &mut progress)?;
                        progress.batch = progress.next_batch(query.needed, most);
                        Ok::<_, QueryError>(!progress.is_complete && progress.batch > 0)
                    },
                );
            self.controls.record_page_entries(visited);
            result?;
            if progress.is_complete || progress.batch == 0 {
                break;
            }
        }
        let is_at_the_end = progress.batch > 0 && !progress.is_complete;
        if is_at_the_end {
            self.look_up(query, scan, &mut progress)?;
            progress.is_complete |= scan.has_every_row;
        }
        if !progress.is_complete {
            self.controls.record_page_path(
                "collection_scan",
                progress.read,
                "ordered_walk_exhausted",
            );
            return Ok(None);
        }
        self.controls
            .record_page_path("ordered_bounded_scan", progress.read, "none");
        self.cassie.runtime.record_read_path_ordered_bounded_scan(
            self.table,
            progress.read,
            &scan.searched.index.name,
        );
        progress.passing.memory.push(memory);
        Ok(Some(progress.passing))
    }

    /// Applies the filter to the pending rows.
    fn look_up(
        &self,
        query: &FirstRows<'_>,
        scan: &OrderedScan<'_>,
        progress: &mut Progress,
    ) -> Result<(), QueryError> {
        let ids = std::mem::take(&mut progress.pending);
        if ids.is_empty() {
            return Ok(());
        }
        progress.read += ids.len();
        let row_bytes = size_of::<(String, (bool, Vec<SemanticValue>))>()
            + scan.columns * size_of::<SemanticValue>();
        let _memory = self.controls.reserve_query_memory(
            ids.iter()
                .fold(0, |bytes, id| bytes + 2 * id.len() + row_bytes),
        )?;
        let named = Arc::new(NamedRows::new(ids.clone(), Vec::new()));
        let Some(mut stream) = scan::projected_scan_stream_with_traversal(
            self.cassie,
            self.session,
            self.table,
            &query.fields,
            None,
            RowTraversal::Named(&named),
            self.controls,
        )?
        else {
            return Err(QueryError::General(format!(
                "the rows of '{}' cannot be read by their ids",
                self.table
            )));
        };
        let functions = std::collections::HashMap::new();
        let filter = ControlledFilter::new(
            query.filter,
            query.params,
            None,
            &functions,
            self.session,
            self.controls,
        );
        let mut rows = std::collections::HashMap::with_capacity(ids.len());
        while let Some(row) = stream.next_retained_row()? {
            let Some(Value::String(id)) = row.get(ROW_IDENTITY_COLUMN) else {
                continue;
            };
            let passes = filter.matches(&row)?;
            rows.insert(id.clone(), (passes, query.position(&row, scan.columns)));
        }
        let mut last = None;
        for id in ids {
            let Some((passes, position)) = rows.remove(&id) else {
                continue;
            };
            if passes {
                progress.passing.ids.insert(id);
                if progress.passing.ids.len() == query.needed {
                    progress.last_needed = Some(position.clone());
                }
            }
            last = Some(position);
        }
        // Sorting the table can put another row at the same position first.
        progress.is_complete = progress.last_needed.is_some()
            && (scan.ties_like_the_table || last.is_some() && last != progress.last_needed);
        Ok(())
    }
}

/// Whether `plan` calls functions that read more than the row they are for.
fn uses_search(plan: &LogicalPlan, params: &[Value]) -> bool {
    let search = SearchFields::for_plan(plan, params);
    search.needs_corpus() || !search.snippets.is_empty()
}

/// Whether each row of the source gives one row of the result.
fn gives_one_value(item: &SelectItem) -> bool {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => true,
        SelectItem::Expr { expr, .. } => is_repeatable(expr),
        SelectItem::Function { function, .. } => {
            is_repeatable(&Expr::Function(Box::new(function.clone())))
        }
        SelectItem::WindowFunction { .. } => false,
    }
}

/// Whether `expr` calls only functions that give one value, the same one each
/// time that the statement asks for it.
pub(in crate::executor::execution) fn is_repeatable(expr: &Expr) -> bool {
    use crate::planner::cte_inlining::{volatile_builtin, volatile_builtin_name};
    let is_repeatable_node = match expr {
        Expr::Function(call) => {
            !volatile_builtin_name(&call.name)
                && crate::sql::functions::function(&call.name)
                    .is_some_and(|known| !volatile_builtin(&call.name, known.id))
        }
        Expr::Exists(_) | Expr::Subquery(_) => false,
        _ => true,
    };
    is_repeatable_node && !expr.any_child(|child| !is_repeatable(child))
}

/// Whether `ORDER BY expr` sorts by a column of the table, and not by an output
/// column of the same name.
fn orders_by_a_stored_column(plan: &LogicalPlan, expr: &Expr) -> bool {
    let key = |expr: &Expr| match expr {
        Expr::Column(column) => Some(ColumnIdentifierPath::reference_field_key(column)),
        _ => None,
    };
    let column = key(expr);
    column.is_some()
        && crate::executor::sort::alias_expr(expr, &plan.projection)
            .is_none_or(|output| key(&output) == column)
}

fn collect_columns(expr: &Expr, fields: &mut Vec<String>) {
    if let Expr::Column(column) = expr {
        let field = ColumnIdentifierPath::reference_field_key(column);
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    let _: std::ops::ControlFlow<()> = expr.try_for_each_child(|child| {
        collect_columns(child, fields);
        std::ops::ControlFlow::Continue(())
    });
}
