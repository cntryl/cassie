//! One fact relation inner-joined to dimension relations on integer keys and
//! folded into scalar aggregates. Typed fact batches probe typed dimension
//! hash builds, so no joined row or document is materialized.
//!
//! Each dimension is read once and filtered by the conjuncts that read only
//! it. Every relation reads the statement snapshot; anything this shape does
//! not prove declines to the general executor before a row is read.

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Arc;

use super::{
    check_controls, consume_spec, eligible, input_calls_routine_subquery, input_supported,
    predicate, QueryError, Spec, State,
};
use crate::executor::batch::{BatchRow, DEFAULT_BATCH_SIZE};
use crate::executor::execution::plan_inspection::SearchFields;
use crate::executor::execution::source::SelectedRows;
use crate::executor::execution::source::{stored_table_context, SourceExecutionEnv};
use crate::executor::execution::{aggregate_signature, statement_snapshot};
use crate::executor::filter::SearchContext;
use crate::executor::projection::expands_json_object_keys;
use crate::executor::scan::{self, TypedScanStream};
use crate::executor::typed_batch::join::HashJoinBuild;
use crate::executor::typed_batch::TypedBatch;
use crate::planner::{lateral_filter::conjuncts, logical::LogicalPlan};
use crate::runtime::finished_inputs::InputView;
use crate::sql::ast::{BinaryOp, Expr, FunctionCall, JoinKind, QuerySource, SelectItem};
use crate::sql::functions::{is_aggregate_function, projection_or_order_has_aggregate};
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::sql::ColumnIdentifierPath;
use crate::types::semantic_index::KeyedSet;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};

/// Wider joins stay on the general executor.
const MAX_RELATIONS: usize = 4;

struct Relation<'p> {
    collection: &'p str,
    /// The row qualifier the binder gave this relation's column references.
    qualifier: String,
    schema: cassie_catalog::CollectionSchema,
    /// Stored fields read from this relation.
    fields: Vec<String>,
    /// Conjuncts that read only this relation, over canonical names.
    filter: Vec<Expr>,
}

impl Relation<'_> {
    fn canonical(&self, field: &str) -> String {
        format!("{}.{field}", self.qualifier)
    }

    fn record_scan(&self, env: &SourceExecutionEnv<'_>, rows: usize) {
        env.cassie.runtime.record_read_path_collection_scan(
            self.collection,
            self.fields.len(),
            rows,
        );
    }

    fn read(&mut self, field: &str) {
        if !self.fields.iter().any(|read| read == field) {
            self.fields.push(field.to_owned());
        }
    }

    fn field_type(&self, field: &str) -> Option<&DataType> {
        self.schema
            .fields
            .iter()
            .find(|entry| entry.name == field)
            .map(|entry| &entry.data_type)
    }
}

/// The dimension joined at `relations[index + 1]` and the key it is probed by.
struct Edge {
    dimension_key: String,
    probe_key: String,
    domain: NumericComparisonDomain,
}

enum Output {
    Aggregate(usize),
    Expression { expr: Expr, name: String },
}

/// The planned inner-join chain: relations, probe edges and pushed-down filters.
pub(super) struct StarJoin<'p> {
    relations: Vec<Relation<'p>>,
    edges: Vec<Edge>,
    joined_filter: Vec<Expr>,
    /// The settings of each searched column, by its canonical name.
    search: Option<SearchContext>,
}

struct Star<'p> {
    join: StarJoin<'p>,
    specs: Vec<Spec>,
    /// Specs whose finished values an output expression reads by signature.
    hidden: Vec<usize>,
    outputs: Vec<Output>,
    _memory: cassie_runtime::controls::QueryMemoryReservation,
}

pub(in crate::executor::execution) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if env.session.is_none()
        || !eligible(plan)
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || !plan.order.is_empty()
        // One row for the whole input is an aggregate's answer only: a select
        // list of constants answers once per joined row.
        || !projection_or_order_has_aggregate(&plan.projection, &plan.order)
        // Only the projection phase turns object keys into rows.
        || expands_json_object_keys(&plan.projection)
        || !matches!(plan.source, QuerySource::Join { .. })
    {
        return Ok(None);
    }
    let Some(mut star) = Star::plan(env, plan)? else {
        return Ok(None);
    };
    if !star.join.reads_statement_snapshot(env)? {
        return Ok(None);
    }
    star.join.search = star.search_settings(env)?;
    check_controls(env.controls)?;
    let selected = crate::executor::execution::source::selective_first_relation_rows(env, plan)?;
    star.execute(env, selected.as_ref())
}

impl<'p> StarJoin<'p> {
    /// Plans `plan.source` as a star join with its WHERE conjuncts pushed down,
    /// or `None` when the source or a conjunct is outside the shape.
    pub(super) fn plan(env: &SourceExecutionEnv<'_>, plan: &'p LogicalPlan) -> Option<Self> {
        if input_calls_routine_subquery(plan, env.user_functions) {
            return None;
        }
        let (relations, ons) = relations(env, &plan.source)?;
        let mut join = Self {
            relations,
            edges: Vec::new(),
            joined_filter: Vec::new(),
            search: None,
        };
        for (dimension, on) in ons.into_iter().enumerate() {
            let edge = join.edge(dimension + 1, on)?;
            join.edges.push(edge);
        }
        if let Some(filter) = plan.filter.as_ref() {
            let mut terms = Vec::new();
            conjuncts(filter, &mut terms);
            for term in terms {
                let (term, mask) = join.canonical(term)?;
                if mask.is_power_of_two() {
                    join.relations[mask.trailing_zeros() as usize]
                        .filter
                        .push(term);
                } else {
                    join.joined_filter.push(term);
                }
            }
        }
        Some(join)
    }

    /// Whether every relation reads the statement snapshot.
    pub(super) fn reads_statement_snapshot(
        &self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<bool, QueryError> {
        statement_snapshot::covers(
            env,
            self.relations.iter().map(|relation| relation.collection),
        )
    }

    /// Every stored field under its canonical name, for type inference.
    pub(super) fn types(&self) -> crate::types::Schema {
        crate::types::Schema::from_iter(self.relations.iter().flat_map(|relation| {
            relation
                .schema
                .fields
                .iter()
                .map(|field| (relation.canonical(&field.name), field.data_type.clone()))
        }))
    }

    fn resolve(&self, name: &str) -> Option<(usize, String)> {
        let reference = ColumnIdentifierPath::parse(name).ok()?;
        let qualifier = reference.namespace_qualifier()?;
        let index = self
            .relations
            .iter()
            .position(|relation| relation.qualifier == qualifier)?;
        let field = self.relations[index]
            .schema
            .fields
            .iter()
            .find(|field| reference.matches_field_name(&field.name))?;
        plain_identifier(&field.name).then(|| (index, field.name.clone()))
    }

    /// Rewrites column references to canonical names, recording each read.
    /// Returns the rewritten expression and the relations it reads as a mask.
    pub(super) fn canonical(&mut self, expr: &Expr) -> Option<(Expr, u32)> {
        let mut names = Vec::new();
        let unsupported = expr.any_descendant_or_self(&mut |node| match node {
            Expr::Exists(_) | Expr::Subquery(_) => true,
            Expr::Column(name) => {
                names.push(name.clone());
                false
            }
            _ => false,
        });
        if unsupported {
            return None;
        }
        let mut renamed = HashMap::with_capacity(names.len());
        let mut mask = 0_u32;
        for name in names {
            let (index, field) = self.resolve(&name)?;
            mask |= 1 << index;
            self.relations[index].read(&field);
            renamed.insert(name, self.relations[index].canonical(&field));
        }
        Some((rename(expr, &renamed), mask))
    }

    fn edge(&mut self, dimension: usize, on: &Expr) -> Option<Edge> {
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
        let (left, right) = (self.resolve(left)?, self.resolve(right)?);
        let ((_, dimension_field), (probe, probe_field)) = if left.0 == dimension {
            (left, right)
        } else if right.0 == dimension {
            (right, left)
        } else {
            return None;
        };
        if probe >= dimension {
            return None;
        }
        let dimension_type = self.relations[dimension].field_type(&dimension_field)?;
        let probe_type = self.relations[probe].field_type(&probe_field)?;
        if !integer(dimension_type) || !integer(probe_type) {
            return None;
        }
        let domain = NumericComparisonDomain::resolve(probe_type, dimension_type);
        self.relations[dimension].read(&dimension_field);
        self.relations[probe].read(&probe_field);
        Some(Edge {
            dimension_key: self.relations[dimension].canonical(&dimension_field),
            probe_key: self.relations[probe].canonical(&probe_field),
            domain,
        })
    }

    pub(super) fn terminal_column(&self, name: &str) -> bool {
        self.resolve(name)
            .is_some_and(|(index, _)| index + 1 == self.relations.len())
    }

    /// Reads every relation once and hands each joined, filtered fact batch to `leaf`.
    /// `Ok(false)` declines before any row is read.
    ///
    /// `selected` names the fact rows an index anchor selects; they are read
    /// by key when every one decodes as typed lanes, and the fact relation is
    /// scanned whole otherwise.
    pub(super) fn run(
        &self,
        env: &SourceExecutionEnv<'_>,
        selected: Option<&SelectedRows>,
        pack_cached_facts: bool,
        leaf: &mut dyn FnMut(&TypedBatch) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        self.run_with_probes(env, selected, pack_cached_facts, None, leaf)
    }

    /// For a terminal DISTINCT, only the next integer probe key determines
    /// the remaining suffix. Do not suppress duplicate dimension payloads.
    pub(super) fn run_distinct(
        &self,
        env: &SourceExecutionEnv<'_>,
        leaf: &mut dyn FnMut(&TypedBatch) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        if self.edges.is_empty() || !self.joined_filter.is_empty() {
            return Ok(false);
        }
        // An earlier match can be deduplicated only if the next probe
        // depends solely on that match. In a star, two facts can share a
        // calendar key but have different region keys. Deduplicate only
        // the terminal probe in that case.
        let linear = self.edges.iter().enumerate().all(|(index, edge)| {
            self.resolve(&edge.probe_key)
                .is_some_and(|(source, _)| source == index)
        });
        let probes = if linear { self.edges.len() } else { 1 };
        let _memory = env
            .controls
            .reserve_query_memory(mul(probes, size_of::<KeyedSet<i64>>())?)?;
        let mut seen = (0..probes)
            .map(|_| KeyedSet::new(Some(env.controls)))
            .collect::<Result<Vec<_>, _>>()?;
        self.run_with_probes(env, None, false, Some(&mut seen), leaf)
    }

    fn run_with_probes(
        &self,
        env: &SourceExecutionEnv<'_>,
        selected: Option<&SelectedRows>,
        pack_cached_facts: bool,
        mut seen: Option<&mut [KeyedSet<i64>]>,
        leaf: &mut dyn FnMut(&TypedBatch) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        // Every stream opens before any reads, so a decline costs no rows.
        let mut streams = Vec::with_capacity(self.relations.len());
        for relation in &self.relations {
            let Some(stream) = TypedScanStream::open(
                env.cassie,
                env.session,
                relation.collection,
                &relation.fields,
                env.controls,
            )?
            else {
                return Ok(false);
            };
            streams.push(stream);
        }
        let mut streams = streams.into_iter();
        let Some(mut fact) = streams.next() else {
            return Ok(false);
        };
        let mut dimensions = Vec::with_capacity(self.edges.len());
        for (relation, mut stream) in self.relations[1..].iter().zip(streams) {
            dimensions.push(load(env, &mut stream, relation, self.search.as_ref())?);
        }
        // The same deterministic barrier the row join offers once its first source is read.
        #[cfg(test)]
        crate::executor::execution::statement_visibility::after_left_source_read();
        let mut builds = Vec::with_capacity(self.edges.len());
        for (edge, dimension) in self.edges.iter().zip(&dimensions) {
            let key = dimension
                .batch
                .column_index(&edge.dimension_key)
                .ok_or_else(missing_key)?;
            let build = HashJoinBuild::new(
                env.controls,
                &dimension.batch,
                key,
                edge.domain,
                false,
                |_| Ok(()),
            )?;
            builds.push((build, edge.probe_key.as_str()));
        }
        let fact_relation = &self.relations[0];
        let fact_filter = conjunction(&fact_relation.filter);
        let joined_filter = conjunction(&self.joined_filter);
        let mut fold_fact = |batch: &TypedBatch, probe_rows| {
            let batch = filter(
                env,
                qualify(env, batch, fact_relation)?,
                fact_filter.as_ref(),
                self.search.as_ref(),
            )?;
            fold(
                env,
                &batch,
                &builds,
                (joined_filter.as_ref(), self.search.as_ref()),
                probe_rows,
                seen.as_deref_mut(),
                leaf,
            )
        };
        let selected = selected.filter(|rows| rows.collection == fact_relation.collection);
        if let Some(selected) = selected {
            if let Some(batches) = read_selected(&mut fact, selected)? {
                for batch in &batches {
                    fold_fact(batch, DEFAULT_BATCH_SIZE)?;
                }
                check_controls(env.controls)?;
                selected.record(env);
                return Ok(true);
            }
        } else if pack_cached_facts
            && self.joined_filter.is_empty()
            && self.relations[1..]
                .iter()
                .all(|relation| relation.filter.is_empty())
        {
            if let [predicate] = fact_relation.filter.as_slice() {
                fact.pack_cached_integer_where(predicate, |reference, field| {
                    fact_relation.canonical(field) == reference
                });
            }
        }
        let mut rows = 0;
        while let Some(batch) = fact.next_batch_bounded(DEFAULT_BATCH_SIZE)? {
            rows += batch.len();
            fold_fact(
                &batch,
                fact.packed_batch_bound().unwrap_or(DEFAULT_BATCH_SIZE),
            )?;
        }
        check_controls(env.controls)?;
        fact_relation.record_scan(env, fact.packed_examined_rows().unwrap_or(rows));
        Ok(true)
    }
}

/// The selected fact rows as typed batches, read by key before any is
/// folded; `None` when one does not decode as lanes, so the caller scans.
fn read_selected(
    fact: &mut TypedScanStream<'_>,
    selected: &SelectedRows,
) -> Result<Option<Vec<TypedBatch>>, QueryError> {
    let mut batches = Vec::with_capacity(selected.ids.len().div_ceil(DEFAULT_BATCH_SIZE));
    for ids in selected.ids.chunks(DEFAULT_BATCH_SIZE) {
        let Some(batch) = fact.try_batch_for_ids(ids)? else {
            return Ok(None);
        };
        batches.push(batch);
    }
    Ok(Some(batches))
}

impl<'p> Star<'p> {
    fn plan(
        env: &SourceExecutionEnv<'_>,
        plan: &'p LogicalPlan,
    ) -> Result<Option<Self>, QueryError> {
        let Some(join) = StarJoin::plan(env, plan) else {
            return Ok(None);
        };
        let memory = env
            .controls
            .reserve_query_memory(mul(plan.projection.len(), add(size_of::<Spec>(), 256)?)?)?;
        let mut star = Self {
            join,
            specs: Vec::new(),
            hidden: Vec::new(),
            outputs: Vec::new(),
            _memory: memory,
        };
        let types = star.join.types();
        for item in &plan.projection {
            if !star.output(env, item, &types) {
                return Ok(None);
            }
        }
        Ok(Some(star))
    }

    /// The settings of the columns that the filters and the aggregates search:
    /// each takes those of its own table.
    fn search_settings(
        &self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<Option<SearchContext>, QueryError> {
        let mut searched = SearchFields::default();
        let filters = self.join.relations.iter().flat_map(|side| &side.filter);
        for expr in filters.chain(&self.join.joined_filter).chain(
            self.specs
                .iter()
                .flat_map(|spec| spec.filter.iter().chain(&spec.expression)),
        ) {
            searched.expression(expr, env.params);
        }
        let mut settings = HashMap::new();
        for relation in &self.join.relations {
            let names = relation
                .fields
                .iter()
                .map(|field| relation.canonical(field))
                .filter(|name| searched.references.contains(name))
                .collect::<Vec<_>>();
            if names.is_empty() {
                continue;
            }
            let references = names.iter().collect::<Vec<_>>();
            let statistics = searched.needs_statistics();
            let context = stored_table_context(env, relation.collection, &references, statistics)?;
            let context = Arc::new(context);
            settings.extend(names.into_iter().map(|name| (name, Arc::clone(&context))));
        }
        Ok((!settings.is_empty()).then(|| SearchContext::default().with_relations(settings)))
    }

    fn output(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        item: &SelectItem,
        types: &crate::types::Schema,
    ) -> bool {
        match item {
            SelectItem::Function { function, alias } if is_aggregate_function(&function.name) => {
                let name = alias
                    .as_deref()
                    .unwrap_or(function.name.as_str())
                    .to_owned();
                let Some(spec) = self.spec(env, function, name, types) else {
                    return false;
                };
                self.specs.push(spec);
                self.outputs.push(Output::Aggregate(self.specs.len() - 1));
                true
            }
            SelectItem::Function { function, .. } => {
                let expr = Expr::Function(Box::new(function.clone()));
                self.expression(env, &expr, item.output_name(), types)
            }
            SelectItem::Expr { expr, .. } => self.expression(env, expr, item.output_name(), types),
            _ => false,
        }
    }

    /// An output computed from finished aggregates, such as `COALESCE(SUM(x), 0)`.
    fn expression(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        expr: &Expr,
        name: String,
        types: &crate::types::Schema,
    ) -> bool {
        let mut calls = Vec::new();
        expr.any_descendant_or_self(&mut |node| {
            if let Expr::Function(function) = node {
                if is_aggregate_function(&function.name) {
                    calls.push(function.clone());
                }
            }
            false
        });
        for function in calls {
            let signature = aggregate_signature(&function);
            if self
                .hidden
                .iter()
                .any(|index| self.specs[*index].name == signature)
            {
                continue;
            }
            let Some(spec) = self.spec(env, &function, signature, types) else {
                return false;
            };
            self.specs.push(spec);
            self.hidden.push(self.specs.len() - 1);
        }
        let outer = super::super::rewrite_aggregate_expr(expr, &[]);
        let reads_only_aggregates = !outer.any_descendant_or_self(&mut |node| match node {
            Expr::Exists(_) | Expr::Subquery(_) => true,
            Expr::Column(name) => !self
                .hidden
                .iter()
                .any(|index| &self.specs[*index].name == name),
            _ => false,
        });
        if reads_only_aggregates {
            self.outputs.push(Output::Expression { expr: outer, name });
        }
        reads_only_aggregates
    }

    fn spec(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        function: &FunctionCall,
        name: String,
        types: &crate::types::Schema,
    ) -> Option<Spec> {
        if function.is_distinct() || !function.order_by.is_empty() {
            return None;
        }
        let state = State::new(&function.name)?;
        let filter = match function.filter.as_deref() {
            Some(filter) => Some(self.join.canonical(filter)?.0),
            None => None,
        };
        let [argument] = function.args.as_slice() else {
            return None;
        };
        let expression = if matches!(argument, Expr::Column(name) if name == "*") {
            if !matches!(state, State::Count(_)) {
                return None;
            }
            None
        } else {
            let (expression, _) = self.join.canonical(argument)?;
            let data_type = crate::sql::binder::infer_expr_type(
                &expression,
                types,
                env.user_functions,
                env.parameter_type_oids,
            )?;
            if !input_supported(&state, &data_type) {
                return None;
            }
            Some(expression)
        };
        Some(Spec {
            column: None,
            name,
            state,
            merge_safe: false,
            distinct: None,
            filter,
            expression,
        })
    }

    fn execute(
        mut self,
        env: &SourceExecutionEnv<'_>,
        selected: Option<&SelectedRows>,
    ) -> Result<Option<Vec<BatchRow>>, QueryError> {
        let specs = &mut self.specs;
        let scope = predicate::Scope {
            params: env.params,
            session: env.session,
            functions: env.user_functions,
            search: self.join.search.as_ref(),
        };
        let served = self.join.run(env, selected, false, &mut |batch| {
            for spec in specs.iter_mut() {
                consume_spec(spec, batch, scope, env.controls)?;
            }
            Ok(())
        })?;
        if !served {
            return Ok(None);
        }
        self.finish(env).map(Some)
    }

    fn finish(self, env: &SourceExecutionEnv<'_>) -> Result<Vec<BatchRow>, QueryError> {
        if env.controls.max_result_rows == 0 {
            return Err(cassie_runtime::CassieError::ResourceLimit(
                "query result row limit exceeded".to_owned(),
            )
            .into());
        }
        let mut names = Vec::with_capacity(self.specs.len());
        let mut values = Vec::with_capacity(self.specs.len());
        for spec in self.specs {
            names.push(ColumnName::from(spec.name));
            values.push(spec.state.finish()?);
        }
        let hidden = BatchRow::from_projected_values(
            self.hidden
                .iter()
                .map(|index| (names[*index].clone(), values[*index].clone()))
                .collect(),
        );
        let mut entries = Vec::with_capacity(self.outputs.len());
        for output in self.outputs {
            entries.push(match output {
                Output::Aggregate(index) => (names[index].clone(), values[index].clone()),
                Output::Expression { expr, name } => {
                    let value = crate::executor::filter::evaluate_expr_value(
                        &hidden,
                        &expr,
                        env.params,
                        None,
                        env.user_functions,
                        env.session,
                        None,
                    )?;
                    (name.into(), value)
                }
            });
        }
        let bytes = entries.iter().try_fold(
            add(
                size_of::<BatchRow>(),
                mul(entries.len(), size_of::<(ColumnName, Value)>())?,
            )?,
            |bytes, (name, value)| {
                add(
                    bytes,
                    add(
                        ColumnName::text_bytes(name.len()),
                        value_clone_bytes(value)?,
                    )?,
                )
            },
        )?;
        let memory = Arc::new(env.controls.reserve_query_memory(bytes)?);
        Ok(vec![
            BatchRow::from_projected_values(entries).with_query_memory(Some(memory))
        ])
    }
}

/// The inner-join chain's relations in source order and each join's condition.
fn relations<'p>(
    env: &SourceExecutionEnv<'_>,
    source: &'p QuerySource,
) -> Option<(Vec<Relation<'p>>, Vec<&'p Expr>)> {
    let mut joins = Vec::new();
    let mut first = source;
    while let QuerySource::Join {
        left,
        right,
        kind,
        on,
        using,
    } = first
    {
        if !matches!(kind, JoinKind::Inner) || !using.is_empty() || joins.len() + 1 == MAX_RELATIONS
        {
            return None;
        }
        joins.push((right.as_ref(), on));
        first = left;
    }
    joins.reverse();
    let mut relations: Vec<Relation<'p>> = Vec::with_capacity(joins.len() + 1);
    for source in std::iter::once(first).chain(joins.iter().map(|(right, _)| *right)) {
        let (collection, qualifier) = match source {
            QuerySource::Collection(name) => {
                // A bare relation contributes its own visible table name to
                // the join, while its physical path still selects the scan.
                let qualifier = crate::catalog::local_name(name);
                if !plain_identifier(&qualifier) {
                    return None;
                }
                (name.as_str(), qualifier)
            }
            QuerySource::Aliased {
                source: inner,
                alias,
                column_aliases,
            } if column_aliases.is_empty() => {
                let QuerySource::Collection(name) = inner.as_ref() else {
                    return None;
                };
                (name.as_str(), cassie_binder::aliases::qualifier(alias))
            }
            _ => return None,
        };
        if relations
            .iter()
            .any(|relation| relation.qualifier == qualifier)
            || crate::catalog::virtual_views::schema(collection).is_some()
            || env.cassie.catalog.get_view(collection).is_some()
            || !scan::uses_controlled_row_scan(env.cassie, collection)
        {
            return None;
        }
        relations.push(Relation {
            collection,
            qualifier,
            schema: env.cassie.catalog.get_schema(collection)?,
            fields: Vec::new(),
            filter: Vec::new(),
        });
    }
    Some((relations, joins.into_iter().map(|(_, on)| on).collect()))
}

struct Dimension {
    batch: TypedBatch,
    _input: Option<InputView>,
}

/// Cache only a complete, unqualified dimension. A multi-page input stays on
/// the ordinary bounded path. Every probe evaluates its own aliases and filter.
fn load(
    env: &SourceExecutionEnv<'_>,
    stream: &mut TypedScanStream<'_>,
    relation: &Relation<'_>,
    search: Option<&SearchContext>,
) -> Result<Dimension, QueryError> {
    let predicate = conjunction(&relation.filter);
    let runtime = &env.cassie.runtime;
    let cache = &runtime.finished_inputs;
    let version = if runtime.can_retain_inputs(env.controls) {
        stream.prepare_finished_input()
    } else {
        None
    };
    if let Some(key) = version {
        if let Some(input) = cache.lookup(key, stream.input_schema(), env.controls)? {
            let batch = qualify(env, input.batch(), relation)?;
            let batch = filter(env, batch, predicate.as_ref(), search)?;
            return Ok(Dimension {
                batch,
                _input: Some(input),
            });
        }
    }
    let mut parts = Vec::new();
    let mut rows = 0;
    let mut input = None;
    while let Some(batch) = stream.next_batch_bounded(DEFAULT_BATCH_SIZE)? {
        if let Some(key) = version.filter(|_| rows == 0) {
            if stream.finished_input_exhausted() {
                env.controls.check_interruption()?;
                input = cache.insert(key, &batch, env.controls);
            }
        }
        rows += batch.len();
        let batch = qualify(env, &batch, relation)?;
        let batch = filter(env, batch, predicate.as_ref(), search)?;
        if batch.len() > 0 {
            parts.push(batch);
        }
    }
    relation.record_scan(env, rows);
    cache.record_dimension_rows(rows);
    if parts.len() == 1 {
        return Ok(Dimension {
            batch: parts.remove(0),
            _input: input,
        });
    }
    let schema = relation
        .fields
        .iter()
        .map(|field| {
            relation
                .field_type(field)
                .map(|data_type| (relation.canonical(field).into(), data_type.clone()))
                .ok_or_else(missing_key)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Dimension {
        batch: concat(env, &schema, &parts)?,
        _input: input,
    })
}

fn concat(
    env: &SourceExecutionEnv<'_>,
    schema: &[(ColumnName, DataType)],
    parts: &[TypedBatch],
) -> Result<TypedBatch, QueryError> {
    let rows = parts.iter().map(TypedBatch::len).sum::<usize>();
    let mut scratch = env
        .controls
        .reserve_query_memory(mul(mul(rows, schema.len())?, size_of::<Value>())?)?;
    let mut columns = vec![Vec::with_capacity(rows); schema.len()];
    let mut lane = 0_usize;
    for part in parts {
        let positions = schema
            .iter()
            .map(|(name, _)| part.column_index(name).ok_or_else(missing_key))
            .collect::<Result<Vec<_>, _>>()?;
        for part_lane in 0..part.len() {
            env.controls.check_interruption_at(lane)?;
            lane += 1;
            for (column, position) in columns.iter_mut().zip(&positions) {
                let value = part.cell(*position, part_lane)?.to_owned();
                scratch.try_grow(value_clone_bytes(&value)?)?;
                column.push(value);
            }
        }
    }
    TypedBatch::from_columns(env.controls, schema, &columns, rows, None)
}

/// Folds one batch through the remaining dimension probes into `leaf`.
/// `joined_filter` is the filter of the joined rows and what it searches with.
fn fold(
    env: &SourceExecutionEnv<'_>,
    batch: &TypedBatch,
    builds: &[(HashJoinBuild<'_>, &str)],
    joined_filter: (Option<&Expr>, Option<&SearchContext>),
    probe_rows: usize,
    mut seen: Option<&mut [KeyedSet<i64>]>,
    leaf: &mut dyn FnMut(&TypedBatch) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    if batch.len() == 0 {
        return Ok(());
    }
    let Some(((build, key), rest)) = builds.split_first() else {
        let batch = filter(env, batch.clone(), joined_filter.0, joined_filter.1)?;
        if batch.len() == 0 {
            return Ok(());
        }
        return leaf(&batch);
    };
    let key = batch.column_index(key).ok_or_else(missing_key)?;
    let compact;
    let batch = if seen.as_ref().is_some_and(|keys| keys.len() == builds.len()) {
        let keys = seen.take().expect("probes have a distinct set");
        let (current, tail) = keys.split_first_mut().expect("one set per probe");
        compact = batch.first_integer_keys(env.controls, key, current)?;
        seen = Some(tail);
        &compact
    } else {
        batch
    };
    let mut probe = build.probe_batch(batch, key, false, probe_rows)?;
    while let Some(matched) = probe.next_batch(usize::MAX)? {
        fold(
            env,
            &matched.batch,
            rest,
            joined_filter,
            probe_rows,
            seen.as_deref_mut(),
            leaf,
        )?;
    }
    Ok(())
}

fn qualify(
    env: &SourceExecutionEnv<'_>,
    batch: &TypedBatch,
    relation: &Relation<'_>,
) -> Result<TypedBatch, QueryError> {
    let names = batch
        .schema()
        .iter()
        .map(|(name, _)| relation.canonical(name))
        .collect();
    batch.renamed(env.controls, names)
}

fn filter(
    env: &SourceExecutionEnv<'_>,
    batch: TypedBatch,
    predicate: Option<&Expr>,
    search: Option<&SearchContext>,
) -> Result<TypedBatch, QueryError> {
    match predicate {
        Some(predicate) if batch.len() > 0 => batch.filter_searching(
            env.controls,
            predicate,
            env.params,
            env.user_functions,
            env.session,
            search,
        ),
        _ => Ok(batch),
    }
}

fn conjunction(terms: &[Expr]) -> Option<Expr> {
    terms.iter().cloned().reduce(|left, right| Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::And,
        right: Box::new(right),
    })
}

fn rename(expr: &Expr, names: &HashMap<String, String>) -> Expr {
    match expr {
        Expr::Column(name) => {
            Expr::Column(names.get(name).cloned().unwrap_or_else(|| name.clone()))
        }
        _ => expr.map_children(|child| rename(child, names)),
    }
}

fn integer(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt
    )
}

/// Canonical names are compared as written, so only plain names qualify.
fn plain_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn missing_key() -> QueryError {
    QueryError::General("typed star join column is missing from its batch".to_owned())
}
