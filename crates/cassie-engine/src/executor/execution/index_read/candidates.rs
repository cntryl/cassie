//! The rows that indexes name for a filter they may cover only in part.
//!
//! The caller checks the whole filter on every row it fetches. So an index is
//! useful as soon as it covers one condition, and reading another one pays
//! when that leaves fewer rows to fetch.

use super::{
    check_timeout, is_zero_number, selected_scalar_spec, Cassie, CassieSession, DataType, Expr,
    IndexChoice, IndexMeta, IndexUse, LogicalPlan, QueryError, QueryExecutionControls,
    ScalarIndexPlanPath, ScalarIndexPredicateResolution, ScalarIndexScanRequest, SelectItem, Value,
};
use crate::catalog::CatalogQueryIndexes;
use crate::executor::execution::projected_read::ProjectedFilteredReadSpec;
use crate::executor::execution::scalar_equality_probe::ControlledScalarCandidates;
use crate::sql::ast::{BinaryOp, QuerySource};
use crate::sql::{ColumnIdentifierPath, IdentifierPath};
use cassie_planner::physical::{conditions, conditions_on_index};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeSet;

type Condition<'a> = cassie_planner::physical::Condition<'a, crate::sql::ast::SubqueryOutcome>;

/// Fetching a row by its id takes about as long as scanning this many rows.
const SCANNED_ROWS_PER_FETCH: u64 = 3;

/// Fetching a row by its id takes longer than reading this many index entries.
const ENTRIES_PER_FETCH: usize = 8;

/// An index is read for at least this many rows, however small the table is.
const LEAST_CANDIDATES: usize = 128;

/// The entries that are read of each index before one of them is preferred.
const FIRST_LOOK: usize = 64;

/// Every row of `table` that can satisfy `filter`, among others. `None` when
/// no index names few enough of them, so scanning the table is the better way.
pub(in crate::executor::execution) fn candidates_for(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    filter: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<ControlledScalarCandidates>, QueryError> {
    let Ok(source) = IdentifierPath::parse(table) else {
        return Ok(None);
    };
    let indexes = cassie.catalog.list_query_indexes(table);
    let visible = |index: &&IndexMeta| {
        session.is_none_or(|session| session.transaction_index_visible(index, &cassie.catalog))
    };
    let most = cassie
        .approximate_row_count(session, table)
        .and_then(|rows| usize::try_from(rows / SCANNED_ROWS_PER_FETCH).ok())
        .map_or(usize::MAX, |rows| rows.max(LEAST_CANDIDATES));
    let search = CandidateSearch {
        cassie,
        session,
        table,
        source,
        params,
        controls,
        indexes: indexes.iter().filter(visible).collect(),
        not_null_fields: &cassie.catalog.not_null_fields(table),
        most,
    };
    match search.rows_of_all(&conditions(filter), &[], most)? {
        Answer::Rows(rows) => Ok(Some(rows)),
        Answer::More | Answer::Unindexed => Ok(None),
    }
}

struct CandidateSearch<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    table: &'a str,
    source: IdentifierPath,
    params: &'a [Value],
    controls: &'a QueryExecutionControls,
    indexes: Vec<&'a IndexMeta>,
    not_null_fields: &'a BTreeSet<String>,
    /// Scanning the table beats fetching more rows than this.
    most: usize,
}

/// A way to name the rows that a filter can accept.
enum Source<'a> {
    Index(IndexScan<'a>),
    /// The rows that satisfy at least one of these conditions.
    Any(Vec<Cow<'a, Expr>>),
}

struct IndexScan<'a> {
    index: &'a IndexMeta,
    requests: Vec<ScalarIndexScanRequest>,
}

enum Answer {
    Rows(ControlledScalarCandidates),
    /// There are more rows than were asked for.
    More,
    /// No index covers the conditions.
    Unindexed,
}

impl<'a> CandidateSearch<'a> {
    /// At most `most` rows for which all of `own` and `shared` can hold, by
    /// indexes that cover some of `own`.
    fn rows_of_all(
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
            let most = found.ids.len().saturating_mul(ENTRIES_PER_FETCH);
            if let Answer::Rows(rows) = self.read(source, &comparisons, most)? {
                found.keep_common(&rows);
            }
        }
        Ok(Answer::Rows(found))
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
            limit = limit.saturating_mul(ENTRIES_PER_FETCH).min(most);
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
                    let hits = self.cassie.scan_index(
                        self.session,
                        self.table,
                        scan.index,
                        &request,
                        self.controls,
                    )?;
                    if hits.len() > most {
                        return Ok(Answer::More);
                    }
                    found.add(ControlledScalarCandidates::of_hits(hits, self.controls)?);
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

    /// Scans of the indexes that cover some of `own`, the likely smallest first.
    fn index_scans(
        &self,
        own: &[Condition<'_>],
        all: &[Condition<'_>],
    ) -> Result<Vec<Source<'a>>, QueryError> {
        let mut not_null_fields = Cow::Borrowed(self.not_null_fields);
        for column in all.iter().filter_map(Condition::compared_column) {
            if !not_null_fields.contains(column) {
                not_null_fields.to_mut().insert(column.to_owned());
            }
        }
        let mut scans = Vec::new();
        for index in &self.indexes {
            let usable = conditions_on_index(all, index).unwrap_or_default();
            let covers_own = usable
                .iter()
                .any(|usable| own.iter().any(|own| std::ptr::eq(own.expr, *usable)));
            let Some(filter) = conjunction(&usable).filter(|_| covers_own) else {
                continue;
            };
            scans.extend(self.index_scan(index, filter, &not_null_fields)?);
        }
        scans.sort_by_key(|scan| {
            let request = scan.requests.first();
            let equal = request.map_or(0, |request| request.equality_prefix.len());
            let keys =
                scan.index.normalized_fields().len() + scan.index.normalized_expressions().len();
            let names_one_row = scan.index.unique && equal == keys;
            (!names_one_row, Reverse(equal))
        });
        Ok(scans.into_iter().map(Source::Index).collect())
    }

    /// A scan of `index` for the rows that satisfy `filter`, which has only
    /// conditions on keys of the index.
    fn index_scan(
        &self,
        index: &'a IndexMeta,
        filter: Expr,
        not_null_fields: &BTreeSet<String>,
    ) -> Result<Option<IndexScan<'a>>, QueryError> {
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
        let plan = rows_of(self.source.clone(), filter);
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
        Ok(Some(IndexScan { index, requests }))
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

fn conjunction(conditions: &[&Expr]) -> Option<Expr> {
    conditions
        .iter()
        .map(|condition| (*condition).clone())
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        })
}

fn rows_of(table: IdentifierPath, filter: Expr) -> LogicalPlan {
    LogicalPlan {
        command: None,
        collection: table.to_string(),
        source: QuerySource::Collection(table),
        ctes: Vec::new(),
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![SelectItem::Wildcard],
        filter: Some(filter),
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }
}
