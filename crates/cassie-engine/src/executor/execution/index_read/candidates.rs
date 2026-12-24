//! The rows that indexes name for a filter they may cover only in part.
//!
//! The caller checks the whole filter on every row it fetches. So an index is
//! useful as soon as it covers one condition, and reading another one pays
//! when that leaves fewer rows to fetch.

use super::constant_bounds::indexable_filter;
use super::expression_keys::with_session_constants;
use super::{
    check_timeout, is_zero_number, selected_scalar_spec, Cassie, CassieSession, DataType, Expr,
    IndexChoice, IndexMeta, IndexUse, LogicalPlan, QueryError, QueryExecutionControls,
    ScalarIndexPlanPath, ScalarIndexPredicateResolution, ScalarIndexScanRequest, SelectItem, Value,
};
use crate::app::StagedIndexScan;
use crate::catalog::CatalogQueryIndexes;
use crate::executor::execution::projected_read::ProjectedFilteredReadSpec;
use crate::executor::execution::scalar_equality_probe::ControlledScalarCandidates;
use crate::sql::ast::{BinaryOp, QuerySource};
use crate::sql::{ColumnIdentifierPath, IdentifierPath};
use cassie_planner::physical::{conditions, conditions_on_index};
use cassie_storage::adapter::{PreparedScalarIndexScan, QueryStorageRequest, StagedIndexRows};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::BTreeSet;

pub(super) type Condition<'a> =
    cassie_planner::physical::Condition<'a, crate::sql::ast::SubqueryOutcome>;

/// What it takes the caller to fetch a row by its id, and how many it can use.
#[derive(Debug, Clone, Copy)]
pub(in crate::executor::execution) struct FetchCost {
    /// The rows that the caller scans in the time of about one fetch.
    pub(in crate::executor::execution) scanned_rows: u64,
    /// The index entries that can be read in less time than one fetch.
    pub(in crate::executor::execution) entries: usize,
    /// An index is read for this many rows, however small the table is.
    pub(in crate::executor::execution) least: usize,
    /// The most rows to look for in a table of unknown size.
    pub(in crate::executor::execution) most: usize,
}

/// How much further each index is read when none was at its end.
const FURTHER_LOOK: usize = 8;

/// The entries that are read of each index before one of them is preferred.
const FIRST_LOOK: usize = 64;

/// Every row of `table` that can satisfy `filter`, among others. `None` when
/// no index names few enough of them, so scanning the table is the better way.
pub(in crate::executor::execution) fn candidates_for(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    filter: (&Expr, &[Value]),
    cost: FetchCost,
    controls: &QueryExecutionControls,
) -> Result<Option<ControlledScalarCandidates>, QueryError> {
    search(
        cassie,
        session,
        table,
        filter,
        cost,
        controls,
        |search, conditions| Ok(search.rows_of_all(conditions, &[], search.most)?.rows()),
    )
}

/// Runs `look` with a search for the rows that satisfy all of the conditions
/// of a filter, when the table has indexes.
pub(super) fn search<T>(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    (filter, params): (&Expr, &[Value]),
    cost: FetchCost,
    controls: &QueryExecutionControls,
    look: impl FnOnce(&CandidateSearch<'_>, &[Condition<'_>]) -> Result<Option<T>, QueryError>,
) -> Result<Option<T>, QueryError> {
    let Ok(source) = IdentifierPath::parse(table) else {
        return Ok(None);
    };
    let indexes = cassie.catalog.list_query_indexes(table);
    let visible = |index: &&IndexMeta| {
        session.is_none_or(|session| session.transaction_index_visible(index, &cassie.catalog))
    };
    let indexes = indexes
        .iter()
        .filter(visible)
        .map(SearchedIndex::new)
        .collect::<Vec<_>>();
    if indexes.is_empty() {
        return Ok(None);
    }
    let most = cassie
        .approximate_row_count(session, table)
        .and_then(|rows| usize::try_from(rows / cost.scanned_rows).ok())
        .map_or(cost.most, |rows| rows.max(cost.least));
    // The condition of an index holds the instant that a date stood for.
    let has_conditions = indexes
        .iter()
        .any(|searched| searched.index.predicate.is_some());
    let fixed = has_conditions
        .then(|| with_session_constants(cassie, table, filter, controls))
        .flatten();
    let filter = fixed.as_ref().unwrap_or(filter);
    let indexable = indexable_filter(cassie, table, filter, params, controls)?;
    let search = CandidateSearch {
        cassie,
        session,
        table,
        source,
        params: &indexable.params,
        controls,
        indexes,
        not_null_fields: &cassie.catalog.not_null_fields(table),
        most,
        entries_per_fetch: cost.entries,
    };
    look(&search, &conditions(&indexable.filter))
}

pub(super) struct CandidateSearch<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) table: &'a str,
    pub(super) source: IdentifierPath,
    pub(super) params: &'a [Value],
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) indexes: Vec<SearchedIndex<'a>>,
    not_null_fields: &'a BTreeSet<String>,
    /// Scanning the table beats fetching more rows than this.
    pub(super) most: usize,
    entries_per_fetch: usize,
}

/// An index of the table, opened when it is first read.
pub(super) struct SearchedIndex<'a> {
    pub(super) index: &'a IndexMeta,
    open: OnceCell<OpenIndex>,
}

/// An index and the rows in it that the transaction has staged.
type OpenIndex = (PreparedScalarIndexScan, Option<StagedIndexScan>);

impl<'a> SearchedIndex<'a> {
    fn new(index: &'a IndexMeta) -> Self {
        Self {
            index,
            open: OnceCell::new(),
        }
    }
}

/// A way to name the rows that a filter can accept.
enum Source<'a> {
    Index(IndexScan<'a>),
    /// The rows that satisfy at least one of these conditions.
    Any(Vec<Cow<'a, Expr>>),
}

struct IndexScan<'a> {
    searched: &'a SearchedIndex<'a>,
    requests: Vec<ScalarIndexScanRequest>,
}

pub(super) enum Answer {
    Rows(ControlledScalarCandidates),
    /// There are more rows than were asked for.
    More,
    /// No index covers the conditions.
    Unindexed,
}

impl Answer {
    pub(super) fn rows(self) -> Option<ControlledScalarCandidates> {
        match self {
            Self::Rows(rows) => Some(rows),
            Self::More | Self::Unindexed => None,
        }
    }
}

impl<'a> CandidateSearch<'a> {
    /// At most `most` rows for which all of `own` and `shared` can hold, by
    /// indexes that cover some of `own`.
    pub(super) fn rows_of_all(
        &self,
        own: &[Condition<'_>],
        shared: &[Condition<'_>],
        most: usize,
    ) -> Result<Answer, QueryError> {
        let all = [own, shared].concat();
        let mut sources = self.index_scans(own, &all)?;
        sources.extend(
            own.iter()
                .filter_map(|condition| alternatives(condition.expr, self.most).map(Source::Any)),
        );
        // Lists do not multiply. Each one only shares an index with the plain
        // comparisons beside it.
        let comparisons = all
            .iter()
            .filter(|condition| condition.compared_column().is_some())
            .cloned()
            .collect::<Vec<_>>();
        let mut found = match self.smallest(&mut sources, &comparisons, most)? {
            Answer::Rows(rows) => rows,
            other => return Ok(other),
        };
        for source in &sources {
            // Fetching the last row takes no longer than reading another index.
            if found.ids.len() <= 1 {
                break;
            }
            let most = found.ids.len().saturating_mul(self.entries_per_fetch);
            if let Answer::Rows(rows) = self.read(source, &comparisons, most)? {
                found.keep_common(&rows);
            }
        }
        Ok(Answer::Rows(found))
    }

    /// The names of the indexes that can cover some of `own`.
    pub(super) fn indexes_for(
        &self,
        own: &[Condition<'_>],
        shared: &[Condition<'_>],
    ) -> Result<BTreeSet<String>, QueryError> {
        let all = [own, shared].concat();
        let mut names = BTreeSet::new();
        for source in self.index_scans(own, &all)? {
            if let Source::Index(scan) = source {
                names.insert(scan.searched.index.name.clone());
            }
        }
        for condition in own {
            let mut every = BTreeSet::new();
            for alternative in alternatives(condition.expr, self.most).unwrap_or_default() {
                let indexes = self.indexes_for(&conditions(&alternative), &all)?;
                if indexes.is_empty() {
                    every.clear();
                    break;
                }
                every.extend(indexes);
            }
            names.append(&mut every);
        }
        Ok(names)
    }

    /// Takes the source that names about the fewest rows out of `sources`. All
    /// of them are read a little, and then further until one is at its end.
    fn smallest(
        &self,
        sources: &mut Vec<Source<'_>>,
        comparisons: &[Condition<'_>],
        most: usize,
    ) -> Result<Answer, QueryError> {
        let mut limit = if sources.len() > 1 {
            FIRST_LOOK.min(most)
        } else {
            most
        };
        while !sources.is_empty() {
            let mut position = 0;
            while let Some(source) = sources.get(position) {
                match self.read(source, comparisons, limit)? {
                    Answer::More => position += 1,
                    Answer::Unindexed => {
                        sources.remove(position);
                    }
                    rows @ Answer::Rows(_) => {
                        sources.remove(position);
                        return Ok(rows);
                    }
                }
            }
            if limit == most {
                break;
            }
            limit = limit.saturating_mul(FURTHER_LOOK).min(most);
        }
        Ok(if sources.is_empty() {
            Answer::Unindexed
        } else {
            Answer::More
        })
    }

    fn read(
        &self,
        source: &Source<'_>,
        comparisons: &[Condition<'_>],
        most: usize,
    ) -> Result<Answer, QueryError> {
        let mut found = ControlledScalarCandidates::default();
        match source {
            Source::Index(scan) => {
                for request in &scan.requests {
                    let request = ScalarIndexScanRequest {
                        limit: most.checked_add(1),
                        ..request.clone()
                    };
                    if !self.scan(scan.searched, &request, most, &mut found)? {
                        return Ok(Answer::More);
                    }
                }
            }
            Source::Any(alternatives) => {
                for alternative in alternatives {
                    check_timeout(self.controls)?;
                    match self.rows_of_all(&conditions(alternative), comparisons, most)? {
                        Answer::Rows(rows) => found.add(rows),
                        other => return Ok(other),
                    }
                    if found.ids.len() > most {
                        return Ok(Answer::More);
                    }
                }
            }
        }
        Ok(Answer::Rows(found))
    }

    /// Adds the rows of `request` to `found`. False when there are more than
    /// `most` of them.
    fn scan(
        &self,
        searched: &SearchedIndex<'_>,
        request: &ScalarIndexScanRequest,
        most: usize,
        found: &mut ControlledScalarCandidates,
    ) -> Result<bool, QueryError> {
        let (prepared, staged) = self.open(searched)?;
        let mut memory = self.controls.reserve_query_memory(0)?;
        let mut hits = 0_usize;
        self.cassie
            .midge
            .visit_prepared_scalar_index_ids_with_staged(
                prepared,
                request,
                staged.as_ref().map(|staged| staged as &dyn StagedIndexRows),
                &self.controls.storage_request(),
                |id| {
                    hits += 1;
                    if hits <= most {
                        memory.try_grow(ControlledScalarCandidates::id_bytes(&id))?;
                        found.ids.insert(id);
                    }
                    Ok::<_, QueryError>(hits <= most)
                },
            )?;
        self.controls.record_page_entries(hits);
        found.memory.push(memory);
        Ok(hits <= most)
    }

    pub(super) fn open<'s>(
        &self,
        searched: &'s SearchedIndex<'_>,
    ) -> Result<&'s OpenIndex, QueryError> {
        if let Some(open) = searched.open.get() {
            return Ok(open);
        }
        let open = (
            self.cassie
                .midge
                .prepare_scalar_index_scan(searched.index)?,
            self.cassie
                .staged_index_scan(self.session, self.table, searched.index)?,
        );
        Ok(searched.open.get_or_init(|| open))
    }

    /// The columns that are not `NULL` in rows that satisfy `conditions`.
    pub(super) fn not_null_fields_given(
        &self,
        conditions: &[Condition<'_>],
    ) -> Cow<'_, BTreeSet<String>> {
        let mut not_null_fields = Cow::Borrowed(self.not_null_fields);
        for column in conditions.iter().filter_map(Condition::compared_column) {
            if !not_null_fields.contains(column) {
                not_null_fields.to_mut().insert(column.to_owned());
            }
        }
        not_null_fields
    }

    /// Scans of the indexes that cover some of `own`, the likely smallest first.
    fn index_scans(
        &'a self,
        own: &[Condition<'_>],
        all: &[Condition<'_>],
    ) -> Result<Vec<Source<'a>>, QueryError> {
        let not_null_fields = self.not_null_fields_given(all);
        let mut scans = Vec::new();
        for searched in &self.indexes {
            let index = searched.index;
            let usable = conditions_on_index(all, index).unwrap_or_default();
            let covers_own = usable
                .iter()
                .any(|usable| own.iter().any(|own| std::ptr::eq(own.expr, *usable)));
            let Some(filter) = conjunction(&usable).filter(|_| covers_own) else {
                continue;
            };
            scans.extend(self.index_scan(searched, filter, &not_null_fields)?);
        }
        scans.sort_by_key(|scan| {
            let request = scan.requests.first();
            let equal = request.map_or(0, |request| request.equality_prefix.len());
            let index = scan.searched.index;
            let keys = index.normalized_fields().len() + index.normalized_expressions().len();
            let names_one_row = index.unique && equal == keys;
            (!names_one_row, Reverse(equal))
        });
        Ok(scans.into_iter().map(Source::Index).collect())
    }

    /// A scan of `index` for the rows that satisfy `filter`, which has only
    /// conditions on keys of the index.
    fn index_scan(
        &self,
        searched: &'a SearchedIndex<'a>,
        filter: Expr,
        not_null_fields: &BTreeSet<String>,
    ) -> Result<Option<IndexScan<'a>>, QueryError> {
        let index = searched.index;
        let every_row = ProjectedFilteredReadSpec {
            collection: self.table.to_owned(),
            scan_fields: Vec::new(),
            scan_limit: None,
        };
        let choice = IndexChoice {
            // The conditions are known to imply the predicate of a partial index.
            index: IndexMeta {
                predicate: None,
                ..index.clone()
            },
            covered: false,
            not_null_fields,
            use_for: IndexUse::Candidates,
        };
        let plan = rows_of(self.source.clone(), Some(filter));
        let Some(spec) = selected_scalar_spec(self.cassie, every_row, &plan, self.params, choice)?
            .filter(|spec| spec.path != ScalarIndexPlanPath::SuffixRangeScan)
        else {
            return Ok(None);
        };
        let requests = match spec.predicate_resolution {
            ScalarIndexPredicateResolution::Unsatisfiable => Vec::new(),
            ScalarIndexPredicateResolution::Exact | ScalarIndexPredicateResolution::Residual => {
                self.with_either_zero(index, spec.request)
            }
        };
        Ok(Some(IndexScan { searched, requests }))
    }

    /// The requests that find what `request` asks for when a zero has either
    /// sign. Both zeros are equal, but the keys of a `FLOAT` column differ.
    fn with_either_zero(
        &self,
        index: &IndexMeta,
        mut request: ScalarIndexScanRequest,
    ) -> Vec<ScalarIndexScanRequest> {
        let fields = index.normalized_fields();
        let is_float_zero = |position: usize, value: &serde_json::Value| {
            is_zero_number(value)
                && fields.get(position).is_some_and(|field| {
                    let field = ColumnIdentifierPath::stored_field_key(field);
                    self.cassie.catalog.field_type(self.table, &field) == Some(DataType::Float)
                })
        };
        let range = request.equality_prefix.len();
        if let Some(bound) = request.lower_bound.as_mut() {
            if is_float_zero(range, &bound.value) {
                bound.value = zero(bound.inclusive);
            }
        }
        if let Some(bound) = request.upper_bound.as_mut() {
            if is_float_zero(range, &bound.value) {
                bound.value = zero(!bound.inclusive);
            }
        }
        let zeros = request.equality_prefix.iter().enumerate();
        let zeros = zeros
            .filter(|(position, value)| is_float_zero(*position, value))
            .map(|(position, _)| position)
            .collect::<Vec<_>>();
        let mut requests = vec![request];
        for position in zeros {
            let mut negative = requests.clone();
            for request in &mut requests {
                request.equality_prefix[position] = zero(false);
            }
            for request in &mut negative {
                request.equality_prefix[position] = zero(true);
            }
            requests.append(&mut negative);
        }
        requests
    }
}

fn zero(negative: bool) -> serde_json::Value {
    serde_json::Value::from(if negative { -0.0 } else { 0.0 })
}

/// The conditions of which one has to hold for `condition` to hold. `None` when
/// it is not an `IN` list or an `OR`, or has more than `most` of them.
fn alternatives(condition: &Expr, most: usize) -> Option<Vec<Cow<'_, Expr>>> {
    let has_alternatives = matches!(
        condition,
        Expr::InList { negated: false, .. }
            | Expr::Binary {
                op: BinaryOp::Or,
                ..
            }
    );
    if !has_alternatives {
        return None;
    }
    let mut found = Vec::new();
    let mut pending = vec![condition];
    while let Some(alternative) = pending.pop() {
        match alternative {
            Expr::Binary {
                left,
                op: BinaryOp::Or,
                right,
            } => pending.extend([right.as_ref(), left.as_ref()]),
            Expr::InList {
                expr,
                values,
                negated: false,
            } if values.len() <= most => found.extend(values.iter().map(|value| {
                Cow::Owned(Expr::Binary {
                    left: expr.clone(),
                    op: BinaryOp::Eq,
                    right: Box::new(value.clone()),
                })
            })),
            Expr::InList { negated: false, .. } => return None,
            _ => found.push(Cow::Borrowed(alternative)),
        }
        if found.len() > most {
            return None;
        }
    }
    Some(found)
}

pub(super) fn conjunction(conditions: &[&Expr]) -> Option<Expr> {
    conditions
        .iter()
        .map(|condition| (*condition).clone())
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        })
}

pub(super) fn rows_of(table: IdentifierPath, filter: Option<Expr>) -> LogicalPlan {
    LogicalPlan {
        command: None,
        collection: table.to_string(),
        source: QuerySource::Collection(table),
        ctes: Vec::new(),
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![SelectItem::Wildcard],
        filter,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }
}
