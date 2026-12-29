//! Stream filtered, aliased inner joins through exact integer index prefixes.
//! A probe may yield multiple rows. Only completed paths own output slots.

use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;
use std::sync::Arc;

use cassie_core::request::accounted::AccountedVec;

use crate::catalog::IndexMeta;
use crate::executor::execution::plan_inspection::SearchFields;
use crate::planner::{lateral_filter::conjuncts, logical::LogicalPlan};
use crate::sql::ast::BinaryOp;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::sql::ColumnIdentifierPath;
use cassie_catalog::CollectionSchema;
use cassie_executor::typed_read_policy::ProvenLayout;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_runtime::request::ExplainPhase;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentRef, PreparedScalarIndexScan, RowTraversal};

#[cfg(any(test, feature = "transport-test-hooks"))]
use crate::app::transport::portal::test_hooks::{take_join_retry_probe, JoinRetryProbe};

use super::super::super::source_collection::qualification_scratch;
use super::super::super::source_rows::RowQualifier;
use super::super::super::source_rows::TerminalDistinctKey;
use super::super::{finish_retained_join, Batch};
use super::{
    filter, has_session_changes, reserve_probe_key, scan, usable_scalar_join_index, BatchRow,
    DataType, Expr, JoinKind, JoinResult, JoinRows, PendingJoinDiagnostic, QueryError, QuerySource,
    SourceExecutionEnv, Value,
};

#[path = "chain/anchor.rs"]
mod anchor;
#[path = "chain/selected.rs"]
mod selected;
use anchor::{Anchor, Seek};
pub(in crate::executor::execution) use selected::{selective_first_relation_rows, SelectedRows};

#[path = "chain/projection.rs"]
mod projection;
use cassie_storage::adapter::fulltext_retrieval::RelationPointReader;
use projection::FieldProjection;

#[path = "chain/pull.rs"]
mod pull;
pub(in crate::executor::execution) use pull::PullLookup;

#[path = "chain/probe.rs"]
mod probe;

#[path = "chain/compact.rs"]
mod compact;

#[path = "chain/distinct.rs"]
mod distinct;

#[path = "chain/output.rs"]
mod output;
use output::{combiner, ChainOutput};

#[cfg(test)]
#[path = "chain_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "chain/search_tests.rs"]
mod search_tests;

#[cfg(test)]
#[path = "chain/anchor_tests.rs"]
mod anchor_tests;

#[cfg(test)]
#[path = "chain/control_tests.rs"]
mod control_tests;

#[cfg(test)]
#[path = "chain/compact_tests.rs"]
mod compact_tests;

#[cfg(test)]
#[path = "chain/demand_tests.rs"]
mod demand_tests;

#[cfg(test)]
#[path = "chain/output_tests.rs"]
mod output_tests;

const MAX_RELATIONS: usize = 8;
// Two fixed identity option keys/decimal values per descriptor, with map node growth.
const LOCATOR_BYTES: usize = 1_536;
const RESERVATION_OWNER_BYTES: usize = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();
// Same bound as the staged scalar probe: a 64-byte two-ID frame plus one
// 10-byte integer component. Account for seek capacity, both bounds, codec
// scratch and the JSON number's owned decimal spelling.
const INTEGER_PROBE_BYTES: usize = (64 + 10) * 4 + 512 + size_of::<serde_json::Value>() + 32;

struct Relation<'a> {
    collection: &'a str,
    qualifier: String,
    /// Every row this relation reads shares the aliases built for its first.
    rows: std::cell::RefCell<RowQualifier>,
    schema: CollectionSchema,
    predicates: Vec<(&'a Expr, &'a str)>,
    projection: Option<FieldProjection>,
    /// How this relation builds its rows, settled with the projection.
    template: std::cell::OnceCell<scan::RowTemplate>,
    /// Opened on the first indexed read, after the projection is settled.
    point_reader: std::cell::OnceCell<RelationPointReader>,
    /// How the reader's proven whole rows map onto the schema, settled by the first one.
    proven: std::cell::OnceCell<Option<ProvenLayout>>,
}

impl<'a> Relation<'a> {
    fn from_source(env: &SourceExecutionEnv<'_>, source: &'a QuerySource) -> Option<Self> {
        let QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } = source
        else {
            return None;
        };
        let QuerySource::Collection(collection) = source.as_ref() else {
            return None;
        };
        if !column_aliases.is_empty() {
            return None;
        }
        let schema = env.cassie.catalog.get_schema(collection)?;
        Self::from_schema(
            env,
            collection,
            cassie_binder::aliases::qualifier(alias),
            schema,
        )
    }

    fn from_schema(
        env: &SourceExecutionEnv<'_>,
        collection: &'a str,
        qualifier: String,
        schema: CollectionSchema,
    ) -> Option<Self> {
        if env.cassie.catalog.get_view(collection).is_some()
            || env.cassie.catalog.is_materialized_projection(collection)
            || has_session_changes(env, collection)
        {
            return None;
        }
        Some(Self {
            collection,
            rows: std::cell::RefCell::new(RowQualifier::new(&qualifier)),
            qualifier,
            schema,
            predicates: Vec::new(),
            projection: None,
            template: std::cell::OnceCell::new(),
            point_reader: std::cell::OnceCell::new(),
            proven: std::cell::OnceCell::new(),
        })
    }

    fn set_projection(&mut self, projection: Option<FieldProjection>) {
        self.projection = projection;
        self.template = std::cell::OnceCell::new();
    }

    /// Without a projection every stored field is kept, even one whose name
    /// does not parse as a SQL column reference.
    fn template(&self) -> &scan::RowTemplate {
        self.template.get_or_init(|| match &self.projection {
            Some(projection) => {
                scan::RowTemplate::projected(&projection.fields, Some(&self.schema))
            }
            None => scan::RowTemplate::whole(Some(&self.schema)),
        })
    }

    fn key_type(&self, field: &str) -> Option<&DataType> {
        self.schema.fields.iter().find_map(|candidate| {
            (ColumnIdentifierPath::matches_stored_field(field, &candidate.name)
                && integer_type(&candidate.data_type))
            .then_some(&candidate.data_type)
        })
    }

    fn index(&self, env: &SourceExecutionEnv<'_>, field: &str) -> Option<IndexMeta> {
        let index = usable_scalar_join_index(env, self.collection, field)?;
        self.can_use_integer_index(env, &index).then_some(index)
    }

    fn can_use_integer_index(&self, env: &SourceExecutionEnv<'_>, index: &IndexMeta) -> bool {
        index
            .normalized_fields()
            .iter()
            .all(|field| self.key_type(field).is_some())
            && env
                .session
                .is_none_or(|session| session.transaction_index_visible(index, &env.cassie.catalog))
    }

    fn verify_index_locator(
        &self,
        env: &SourceExecutionEnv<'_>,
        index: Option<&mut IndexMeta>,
    ) -> Result<bool, QueryError> {
        let controls = env.controls.storage_request();
        let Some(relation_id) = env.cassie.catalog.collection_storage_id(self.collection) else {
            return Ok(false);
        };
        let suffix = index
            .as_ref()
            .and_then(|index| index.fields.get(1..))
            .unwrap_or_default();
        if !env.cassie.midge.statement_scalar_join_schema_matches(
            self.collection,
            relation_id,
            self.schema
                .fields
                .iter()
                .map(|field| (field.name.as_str(), &field.data_type)),
            suffix,
            &controls,
        )? {
            return Ok(false);
        }
        if let Some(index) = index {
            let Some((relation_id, storage_id)) =
                env.cassie
                    .midge
                    .statement_scalar_index_locator(index, relation_id, &controls)?
            else {
                return Ok(false);
            };
            index.set_storage_ids(relation_id, storage_id);
        }
        Ok(true)
    }

    fn project(
        &self,
        env: &SourceExecutionEnv<'_>,
        document: &DocumentRef,
    ) -> Result<BatchRow, QueryError> {
        let (memory, row) = scan::own_document(document, self.template(), env.controls)?;
        self.qualify(env, memory, row)
    }

    /// [`Self::project`] of the whole-row document a proven point read stands for.
    fn project_proven(
        &self,
        env: &SourceExecutionEnv<'_>,
        id: &str,
        values: Vec<cassie_storage::adapter::ProvenValue>,
        layout: &ProvenLayout,
    ) -> Result<BatchRow, QueryError> {
        let (memory, row) = scan::own_proven_document(
            id,
            values,
            layout,
            (&self.schema, self.template()),
            env.controls,
        )?;
        self.qualify(env, memory, row)
    }

    fn qualify(
        &self,
        env: &SourceExecutionEnv<'_>,
        mut memory: QueryMemoryReservation,
        row: BatchRow,
    ) -> Result<BatchRow, QueryError> {
        #[cfg(test)]
        compact_tests::qualified();
        memory.try_grow(add(
            self.rows.borrow().pending_bytes(&row)?,
            RESERVATION_OWNER_BYTES,
        )?)?;
        let _scratch = qualification_scratch(env, &self.qualifier)?;
        let row = self
            .rows
            .borrow_mut()
            .qualify(row)
            .with_query_memory(Some(Arc::new(memory)));
        // One row of a driver or probe loop, which checks the deadline.
        env.controls.check_canceled()?;
        Ok(row)
    }

    fn accepts(&self, env: &SourceExecutionEnv<'_>, row: &BatchRow) -> Result<bool, QueryError> {
        for (predicate, reference) in &self.predicates {
            let _lookup_scratch =
                env.controls
                    .reserve_query_memory(scan::identifier_scratch_bytes(
                        reference.len(),
                        Some(&self.schema),
                    )?)?;
            let memory = filter::EvaluationMemory::new(env.controls)?;
            let value = filter::evaluate_source_argument(
                row,
                predicate,
                env.params,
                env.user_functions,
                env.session,
                env.controls,
                &memory,
            )?;
            if !matches!(value, Value::Bool(true)) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

const fn integer_type(kind: &DataType) -> bool {
    matches!(kind, DataType::SmallInt | DataType::Int | DataType::BigInt)
}

struct Probe<'a> {
    relation: Relation<'a>,
    index: IndexMeta,
    /// The relation, counted from the first, whose row holds the `left` key.
    source: usize,
    /// `index` resolved once for the statement snapshot, on the first probe.
    prepared: std::cell::OnceCell<PreparedScalarIndexScan>,
    left: &'a str,
    right: &'a str,
}

struct Chain<'a> {
    first: Relation<'a>,
    anchor: Option<Anchor>,
    probes: Vec<Probe<'a>>,
    /// The fields joined rows keep for the phases after `WHERE`.
    output: Option<ChainOutput>,
    #[cfg(any(test, feature = "transport-test-hooks"))]
    retry_probe: Option<JoinRetryProbe>,
}

impl<'a> Chain<'a> {
    fn from_plan(env: &SourceExecutionEnv<'_>, plan: &'a LogicalPlan) -> Option<Self> {
        if plan.limit.is_some() || plan.offset.is_some() || plan.set.is_some() {
            return None;
        }

        let mut edges = Vec::new();
        let first = split_chain(&plan.source, &mut edges)?;
        // The ordinary source builds the search corpus from all joined rows
        // before applying WHERE. Pushing predicates into either input would
        // change BM25 statistics and the vocabulary used for expansion.
        if edges.is_empty() || SearchFields::for_plan(plan, env.params).needs_corpus() {
            return None;
        }
        let first = Relation::from_source(env, first)?;
        let mut relations = vec![first];
        let mut steps = Vec::new();
        for (source, on) in edges.into_iter().rev() {
            let relation = Relation::from_source(env, source)?;
            if relations
                .iter()
                .any(|prior| prior.qualifier == relation.qualifier)
            {
                return None;
            }
            let (index, left, right) = bind_probe(env, &relations, &relation, on)?;
            let (source, _) = locate_column(&relations, left)?;
            steps.push((index, source, left, right));
            relations.push(relation);
        }
        let mut terms = Vec::new();
        conjuncts(plan.filter.as_ref()?, &mut terms);
        for term in terms {
            let (column, _) = integer_predicate(term)?;
            let (position, field) = locate_column(&relations, column)?;
            let relation = &mut relations[position];
            relation.key_type(&field)?;
            relation.predicates.push((term, column));
        }
        // Each probe reads its key from its source relation's row alone. A
        // combined row would resolve the qualified key name the same way unless
        // some relation stores a field under exactly that name.
        if steps.iter().any(|(_, _, left, _)| {
            relations.iter().any(|relation| {
                relation
                    .schema
                    .fields
                    .iter()
                    .any(|field| field.name == *left)
            })
        }) {
            return None;
        }
        let mut relations = relations.into_iter();
        let first = relations.next()?;
        let anchor = Anchor::select(env, &first);
        let probes = steps
            .into_iter()
            .zip(relations)
            .map(|((index, source, left, right), relation)| Probe {
                relation,
                index,
                source,
                prepared: std::cell::OnceCell::new(),
                left,
                right,
            })
            .collect();
        Some(Self {
            first,
            anchor,
            probes,
            output: None,
            #[cfg(any(test, feature = "transport-test-hooks"))]
            retry_probe: None,
        })
    }

    fn uses_statement_snapshot(&self, env: &SourceExecutionEnv<'_>) -> Result<bool, QueryError> {
        crate::executor::execution::statement_snapshot::covers(
            env,
            std::iter::once(self.first.collection)
                .chain(self.probes.iter().map(|probe| probe.relation.collection)),
        )
    }
}

fn split_chain<'a>(
    mut source: &'a QuerySource,
    edges: &mut Vec<(&'a QuerySource, &'a Expr)>,
) -> Option<&'a QuerySource> {
    while let QuerySource::Join {
        left,
        right,
        kind,
        on,
        using,
    } = source
    {
        if !matches!(kind, JoinKind::Inner) || !using.is_empty() || edges.len() == MAX_RELATIONS - 1
        {
            return None;
        }
        edges.push((right, on));
        source = left;
    }
    Some(source)
}

fn locate_column(relations: &[Relation<'_>], column: &str) -> Option<(usize, String)> {
    let path = ColumnIdentifierPath::parse(column).ok()?;
    let qualifier = path.namespace_qualifier()?;
    let position = relations
        .iter()
        .position(|relation| relation.qualifier == qualifier)?;
    Some((position, path.field_lookup_key()))
}

fn bind_probe<'a>(
    env: &SourceExecutionEnv<'_>,
    left_relations: &[Relation<'_>],
    right_relation: &Relation<'_>,
    on: &'a Expr,
) -> Option<(IndexMeta, &'a str, &'a str)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = on
    else {
        return None;
    };
    let (Expr::Column(left), Expr::Column(right)) = (left.as_ref(), right.as_ref()) else {
        return None;
    };
    for (prior, incoming) in [(left, right), (right, left)] {
        let Some((position, prior_field)) = locate_column(left_relations, prior) else {
            continue;
        };
        let (_, incoming_field) = locate_column(std::slice::from_ref(right_relation), incoming)?;
        if left_relations[position].key_type(&prior_field)?
            != right_relation.key_type(&incoming_field)?
        {
            return None;
        }
        return Some((right_relation.index(env, &incoming_field)?, prior, incoming));
    }
    None
}

/// An anchor requires a first-relation integer equality in the original
/// conjuncts. Use the chain's own predicate and qualifier rules.
pub(in crate::executor::execution) fn excludes_anchor(plan: &LogicalPlan, first: &str) -> bool {
    let Some(filter) = &plan.filter else {
        return true;
    };
    let mut terms = Vec::new();
    conjuncts(filter, &mut terms);
    terms.iter().all(|term| {
        let Some((column, Some(_))) = integer_predicate(term) else {
            return true;
        };
        ColumnIdentifierPath::parse(column).is_ok_and(|path| {
            path.namespace_qualifier()
                .is_some_and(|qualifier| qualifier != first)
        })
    })
}

/// No early evaluation of volatile, correlated, casted or type-coercing terms.
fn integer_predicate(expr: &Expr) -> Option<(&str, Option<i64>)> {
    match expr {
        Expr::Binary { left, op, right }
            if matches!(
                op,
                BinaryOp::Eq | BinaryOp::Lt | BinaryOp::Lte | BinaryOp::Gt | BinaryOp::Gte
            ) =>
        {
            let ((Expr::Column(column), Expr::IntegerLiteral(value))
            | (Expr::IntegerLiteral(value), Expr::Column(column))) =
                (left.as_ref(), right.as_ref())
            else {
                return None;
            };
            Some((column, matches!(op, BinaryOp::Eq).then_some(*value)))
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } if matches!(
            (low.as_ref(), high.as_ref()),
            (Expr::IntegerLiteral(_), Expr::IntegerLiteral(_))
        ) =>
        {
            let Expr::Column(column) = expr.as_ref() else {
                return None;
            };
            Some((column, None))
        }
        _ => None,
    }
}

#[derive(Default)]
struct ReadCounts {
    first: usize,
    probes: usize,
}

fn visit_index(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    (index, prepared): (&IndexMeta, &std::cell::OnceCell<PreparedScalarIndexScan>),
    seek: Seek,
    mut visit: impl FnMut(BatchRow, bool) -> Result<(), QueryError>,
) -> Result<usize, QueryError> {
    visit_index_hits(env, relation, (index, prepared), seek, |id, hit| {
        relation.visit_qualified(env, id, hit, &mut visit)
    })
}

fn visit_index_hits(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    (index, prepared): (&IndexMeta, &std::cell::OnceCell<PreparedScalarIndexScan>),
    seek: Seek,
    mut visit: impl FnMut(&str, projection::Hit<'_>) -> Result<(), QueryError>,
) -> Result<usize, QueryError> {
    let _key_memory = env.controls.reserve_query_memory(seek.scratch_bytes())?;
    #[cfg(test)]
    if matches!(seek, Seek::Equality(_)) {
        compact_tests::owned_request();
    }
    let request = seek.request();
    let mut entries = 0;
    if prepared.get().is_none() {
        let resolved = env.cassie.midge.prepare_scalar_index_scan(index)?;
        prepared.get_or_init(|| resolved);
    }
    let prepared = prepared
        .get()
        .ok_or_else(|| QueryError::General("prepared join index scan is missing".to_owned()))?;
    env.cassie.midge.visit_prepared_scalar_index_ids(
        prepared,
        &request,
        &env.controls.storage_request(),
        |id| {
            #[cfg(test)]
            if matches!(seek, Seek::Equality(_)) {
                compact_tests::owned_id();
            }
            entries += 1;
            relation.read_indexed(env, &id, |hit| visit(&id, hit))?;
            Ok::<_, QueryError>(true)
        },
    )?;
    seek.record(env, relation, index, entries);
    Ok(entries)
}

fn visit_anchor(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    anchor: &Anchor,
    candidates: Option<AccountedVec<String>>,
    mut visit: impl FnMut(BatchRow) -> Result<(), QueryError>,
) -> Result<usize, QueryError> {
    let mut accepted = |row, matches| if matches { visit(row) } else { Ok(()) };
    if matches!(anchor.seek, Seek::Equality(_)) {
        let prepared = std::cell::OnceCell::new();
        return visit_index(
            env,
            relation,
            (&anchor.index, &prepared),
            anchor.seek,
            accepted,
        );
    }
    let (mut ids, _memory) = candidates.expect("collected prefix or range").into_parts();
    let entries = ids.len();
    // Heap and column source cursors enumerate lexical row IDs. The index
    // orders by indexed columns first, which can change order-sensitive
    // aggregates such as SUM(float). Restore source order with IDs alone.
    anchor::restore_order(&mut ids, env.controls)?;
    for (position, id) in ids.iter().enumerate() {
        #[cfg(test)]
        let _pressure = control_tests::at(env.controls, control_tests::Step::Replay(position))?;
        env.controls.check_interruption_at(position)?;
        if position > 0 && ids[position - 1] == *id {
            continue;
        }
        relation.read_indexed(env, id, |hit| {
            relation.visit_qualified(env, id, hit, &mut accepted)
        })?;
    }
    anchor.seek.record(env, relation, &anchor.index, entries);
    Ok(entries)
}

fn join_probes(
    env: &SourceExecutionEnv<'_>,
    probes: &[Probe<'_>],
    directories: &mut [probe::Directory],
    rows: &[&BatchRow],
    output: &mut JoinRows,
    counts: &mut ReadCounts,
) -> Result<(), QueryError> {
    // Called once per driver row: the driver loop checks the deadline.
    env.controls.check_canceled()?;
    let (probe, remaining) = probes
        .split_first()
        .expect("chain includes at least one probe");
    let source = rows
        .get(probe.source)
        .ok_or_else(|| QueryError::General("join chain probe source is missing".to_owned()))?;
    let _left_key = reserve_probe_key(env, source, probe.left, NumericComparisonDomain::Exact)?;
    let Some(&Value::Int64(key)) = source.get(probe.left) else {
        return Ok(());
    };
    let (directory, tail) = match directories.split_first_mut() {
        Some((slot, tail)) => (slot.as_mut(), tail),
        None => (None, &mut [][..]),
    };
    // Rows are combined once, at the last probe; earlier probes pass the
    // matched rows down by reference.
    let _stack = env
        .controls
        .reserve_query_memory(size_of::<&BatchRow>() * (rows.len() + 1))?;
    let entries = probe.visit(env, key, None, directory, |right| {
        let mut joined = Vec::with_capacity(rows.len() + 1);
        joined.extend_from_slice(rows);
        joined.push(right);
        if remaining.is_empty() {
            output.try_push_joined(&joined, |rows| Ok(Some(rows.combine(&joined))))?;
        } else {
            join_probes(env, remaining, tail, &joined, output, counts)?;
        }
        Ok(())
    })?;
    counts.probes += entries;
    Ok(())
}

enum Traversal<'a> {
    Paths(&'a mut [probe::Directory]),
    Distinct(&'a mut [distinct::Step]),
}

fn execute_driver(
    env: &SourceExecutionEnv<'_>,
    chain: &Chain<'_>,
    mut traversal: Traversal<'_>,
    candidates: Option<AccountedVec<String>>,
) -> Result<JoinResult, QueryError> {
    let anchor = chain.anchor.as_ref();
    let mut output = JoinRows::with_combiner(env.controls, combiner(chain.output.as_ref()))?;
    let mut counts = ReadCounts::default();
    let mut consume = |row: BatchRow| {
        #[cfg(any(test, feature = "transport-test-hooks"))]
        if let Some(probe) = &chain.retry_probe {
            probe.before_next_row(env.controls, output.len())?;
        }
        let probes = chain.probes.as_slice();
        match &mut traversal {
            Traversal::Paths(directories) => {
                join_probes(env, probes, directories, &[&row], &mut output, &mut counts)
            }
            Traversal::Distinct(steps) => {
                distinct::visit(env, probes, steps, &row, &mut output, &mut counts)
            }
        }
    };
    counts.first = if let Some(anchor) = anchor {
        visit_anchor(env, &chain.first, anchor, candidates, &mut consume)?
    } else {
        #[cfg(test)]
        let _pressure = control_tests::at(env.controls, control_tests::Step::Scan)?;
        let rows = env.cassie.midge.scan_rows_until_with_traversal(
            chain.first.collection,
            chain.first.decode(),
            RowTraversal::CompleteSource,
            &env.controls.storage_request(),
            |document| {
                let row = chain.first.project(env, &document)?;
                if chain.first.accepts(env, &row)? {
                    consume(row)?;
                }
                Ok::<_, QueryError>(true)
            },
        )?;
        env.cassie.runtime.record_read_path_collection_scan(
            chain.first.collection,
            chain.first.scan_field_count(),
            rows,
        );
        rows
    };
    let matched_rows = output.len();
    Ok(JoinResult::new(
        output,
        PendingJoinDiagnostic::Scalar {
            operator: "indexed_join_chain",
            left_rows: counts.first,
            right_rows: counts.probes,
            matched_rows,
        },
    ))
}

impl Chain<'_> {
    fn optional_anchor(&self) -> Option<&Anchor> {
        self.anchor
            .as_ref()
            .filter(|anchor| !matches!(anchor.seek, Seek::Equality(_)))
    }

    fn try_driver(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
        locators: &mut QueryMemoryReservation,
        reuse_started: Option<&mut bool>,
    ) -> Result<Option<CompletedChain>, QueryError> {
        // The retained descriptor owns its locator lease until removed.
        if self.anchor.is_some() && locators.bytes() == self.probes.len() * LOCATOR_BYTES {
            locators.try_grow(LOCATOR_BYTES)?;
        }
        if !self
            .first
            .verify_index_locator(env, self.anchor.as_mut().map(|anchor| &mut anchor.index))?
        {
            return Ok(None);
        }
        self.project_fields(env, plan)?;
        self.output = self.output_fields(env, plan)?;
        env.controls
            .with_explain_phase(ExplainPhase::JoinExecute, None, || {
                let candidates = self
                    .optional_anchor()
                    .map(|anchor| anchor.row_ids(env))
                    .transpose()?;
                if let Some(started) = reuse_started {
                    *started = true;
                    if distinct::eligible(plan, &self.probes)
                        && self
                            .output
                            .as_mut()
                            .is_some_and(|output| output.rebase_to_terminal(self.probes.len()))
                    {
                        let mut steps =
                            distinct::steps(env, &self.probes, self.output.as_ref(), locators)?;
                        let terminal_key = distinct::terminal_key(env, plan, &self.probes);
                        return execute_driver(
                            env,
                            self,
                            Traversal::Distinct(steps.get_mut()),
                            candidates,
                        )
                        .map(|joined| (joined, terminal_key));
                    }
                    let mut directories = probe::directories(env, &self.probes, locators)?;
                    execute_driver(
                        env,
                        self,
                        Traversal::Paths(directories.get_mut()),
                        candidates,
                    )
                    .map(|joined| (joined, None))
                } else {
                    execute_driver(env, self, Traversal::Paths(&mut []), candidates)
                        .map(|joined| (joined, None))
                }
            })
            .map(Some)
    }

    fn prepare_retry(&mut self, env: &SourceExecutionEnv<'_>) -> Result<(), QueryError> {
        // An abandoned DISTINCT attempt can have rebased these fields.
        self.output = None;
        // A cached point reader decodes the projection it was opened with.
        self.first.set_projection(None);
        self.first.point_reader = std::cell::OnceCell::new();
        self.first.proven = std::cell::OnceCell::new();
        for probe in &mut self.probes {
            probe.prepared = std::cell::OnceCell::new();
            probe.relation.set_projection(None);
            probe.relation.point_reader = std::cell::OnceCell::new();
            probe.relation.proven = std::cell::OnceCell::new();
        }
        #[cfg(test)]
        let _pressure = control_tests::at(env.controls, control_tests::Step::Retry)?;
        env.controls.check_interruption()?;
        #[cfg(any(test, feature = "transport-test-hooks"))]
        if let Some(probe) = &self.retry_probe {
            probe.before_retry(env.controls);
            env.controls.check_interruption()?;
        }
        Ok(())
    }

    fn execute(
        mut self,
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
    ) -> Result<Option<CompletedChain>, QueryError> {
        let probe_bytes = self.probes.len() * LOCATOR_BYTES;
        let mut locators = env.controls.reserve_query_memory(probe_bytes)?;
        for probe in &mut self.probes {
            if !probe
                .relation
                .verify_index_locator(env, Some(&mut probe.index))?
            {
                return Ok(None);
            }
        }
        let mut reuse_started = self.probes.iter().any(Probe::unique_key).then_some(false);
        if reuse_started.is_none() && self.optional_anchor().is_none() {
            return self.try_driver(env, plan, &mut locators, None);
        }
        #[cfg(any(test, feature = "transport-test-hooks"))]
        {
            self.retry_probe = take_join_retry_probe(env.cassie);
        }

        // Each serial attempt owns its IDs, optional probe directories and
        // unpublished output. Only a fresh refusal permits a transition.
        let memory = env.controls.request_memory();
        let refused = |result: &Result<_, QueryError>, before| {
            matches!(
                result,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ) && memory.budget_refusal_revision() != before
        };
        let mut before = memory.budget_refusal_revision();
        let mut result = self.try_driver(env, plan, &mut locators, reuse_started.as_mut());
        if reuse_started == Some(true) && refused(&result, before) {
            // Restore the ordinary join once, including the original bounds.
            self.prepare_retry(env)?;
            before = memory.budget_refusal_revision();
            result = self.try_driver(env, plan, &mut locators, None);
        }
        if self.optional_anchor().is_some() && refused(&result, before) {
            // The ordinary driver's independent fallback never enables reuse.
            self.anchor = None;
            locators.shrink_to(probe_bytes);
            self.prepare_retry(env)?;
            return self.try_driver(env, plan, &mut locators, None);
        }
        result
    }
}

type CompletedChain = (JoinResult, Option<TerminalDistinctKey>);
type ChainedSource =
    Result<Option<(Vec<Batch>, Vec<String>, Option<TerminalDistinctKey>)>, QueryError>;

/// Fewest anchor entries that still make a whole-table scan worth weighing.
const SCAN_WEIGH_FLOOR: u64 = 64;
/// A point read per anchored row costs about this many sequential lane rows.
const POINT_READ_SCAN_RATIO: u64 = 64;

/// Whether [`try_execute_indexed_join_chain`] would take this plan and read its
/// first relation through a selective index anchor: one that visits fewer
/// entries than a whole typed scan of the relation costs in point reads.
/// Reads index entries only, never rows.
pub(in super::super::super) fn indexed_join_chain_anchors(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<bool, QueryError> {
    let limits = env.cassie.runtime.limits();
    if env.session.is_none()
        || limits.vectorized_joins_enabled
        || limits.operator_switching_enabled.is_enabled()
    {
        return Ok(false);
    }
    let Some(chain) = Chain::from_plan(env, plan) else {
        return Ok(false);
    };
    let Some(anchor) = chain.anchor.as_ref() else {
        return Ok(false);
    };
    if !chain.uses_statement_snapshot(env)? {
        return Ok(false);
    }
    let rows = env
        .cassie
        .catalog
        .get_cardinality_stats(chain.first.collection)
        .filter(|stats| stats.hydrated)
        .map_or(0, |stats| stats.row_count);
    anchor.visits_fewer_than(env, SCAN_WEIGH_FLOOR.max(rows / POINT_READ_SCAN_RATIO))
}

/// A chain without an anchor reads its first table whole. That takes little
/// time for so many rows.
const FEW_ROWS: u64 = 128;

/// Whether the chain would read a large table whole although indexes name the
/// rows of one of its tables.
fn reads_too_many_rows(
    env: &SourceExecutionEnv<'_>,
    chain: &Chain<'_>,
    plan: &LogicalPlan,
) -> Result<bool, QueryError> {
    let rows = env
        .cassie
        .approximate_row_count(env.session, chain.first.collection);
    if rows.is_some_and(|rows| rows <= FEW_ROWS) {
        return Ok(false);
    }
    match super::super::JoinInputs::of(env, plan) {
        Some(inputs) => inputs.name_rows_of(env, &plan.source, None),
        None => Ok(false),
    }
}

pub(in super::super::super) fn try_execute_indexed_join_chain(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> ChainedSource {
    // The public sessionless executors can hold a data snapshot without the
    // statement's catalog publication guard used to select physical indexes.
    if env.session.is_none() {
        return Ok(None);
    }
    let limits = env.cassie.runtime.limits();
    if limits.vectorized_joins_enabled || limits.operator_switching_enabled.is_enabled() {
        return Ok(None);
    }
    let Some(chain) = Chain::from_plan(env, plan) else {
        return Ok(None);
    };
    if !chain.uses_statement_snapshot(env)? {
        return Ok(None);
    }
    if chain.anchor.is_none() && reads_too_many_rows(env, &chain, plan)? {
        return Ok(None);
    }
    let Some((joined, terminal_key)) = chain.execute(env, plan)? else {
        return Ok(None);
    };
    finish_retained_join(env, joined)
        .map(|(batches, text_fields)| Some((batches, text_fields, terminal_key)))
}
