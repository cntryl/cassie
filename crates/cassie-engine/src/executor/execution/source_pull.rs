//! Private generated-source cursor tree; ordinary consumers never expand a source first.

use std::mem::size_of;
use std::sync::Arc;

use super::super::subquery_runs::Subqueries;
use super::filter::SearchContext;
use super::plan_inspection::SearchFields;
use super::{
    BatchRow, CteContext, Expr, JoinKind, LogicalPlan, QueryError, QuerySource, SourceExecutionEnv,
    SourceRowScope, Value,
};
use cassie_runtime::controls::QueryMemoryReservation;

enum Cursor<'a> {
    Collection(Box<super::source_collection_pull::Cursor<'a>>),
    Empty,
    Unnest(super::source_set_function::Cursor),
    Series(Box<super::source_series::Cursor>),
    Alias {
        inner: Box<Self>,
        qualified: QualifiedRows,
    },
    Rows(std::vec::IntoIter<BatchRow>),
    Join(Box<JoinCursor<'a>>),
    SelectSetFunctions(Vec<Self>),
    Query(Box<QueryCursor<'a>>),
}

/// Gives a cursor's rows one set of qualified names, charged to the cursor.
struct QualifiedRows {
    qualifier: super::RowQualifier,
    memory: QueryMemoryReservation,
}

impl QualifiedRows {
    fn new(qualifier: &str, memory: QueryMemoryReservation) -> Self {
        Self {
            qualifier: super::RowQualifier::new(qualifier),
            memory,
        }
    }

    fn qualify(&mut self, row: BatchRow) -> Result<BatchRow, QueryError> {
        self.memory.try_grow(self.qualifier.pending_bytes(&row)?)?;
        Ok(self.qualifier.qualify(row))
    }
}

struct QueryCursor<'a> {
    input: Cursor<'a>,
    plan: LogicalPlan,
    qualified: QualifiedRows,
    outer: Option<BatchRow>,
    pending: super::projection::OwnedExpandedIter,
    skipped: usize,
    emitted: usize,
    predicate: Option<Predicate>,
    snippet: Option<Box<SearchContext>>,
}

enum Predicate {
    Ready {
        expression: Option<Expr>,
        _memory: QueryMemoryReservation,
    },
    Correlated,
}

struct JoinCursor<'a> {
    left: Cursor<'a>,
    right: Option<Cursor<'a>>,
    lookup: Option<Box<super::source_join::PullLookup>>,
    lookup_checked: bool,
    current: Option<BatchRow>,
    template: BatchRow,
    kind: JoinKind,
    source: QuerySource,
    /// The enclosing rows that `ON` and the right side read.
    scopes: super::source_join::LateralScopes,
    matched: bool,
    traversal: cassie_storage::adapter::RowTraversal<'static>,
    _memory: QueryMemoryReservation,
}

impl<'a> Cursor<'a> {
    fn open(
        env: &SourceExecutionEnv<'a>,
        source: &QuerySource,
        ctes: &mut CteContext,
        scope: SourceRowScope<'_>,
        qualify: bool,
        traversal: cassie_storage::adapter::RowTraversal<'_>,
    ) -> Result<Self, QueryError> {
        env.controls.check_interruption()?;
        match source {
            QuerySource::Collection(name) => {
                if let Some(cursor) =
                    super::source_collection_pull::Cursor::open(env, name, qualify, traversal)?
                {
                    // Cursor::open already retains size_of::<Self>() in its own lease,
                    // which covers this moved heap allocation for the cursor lifetime.
                    return Ok(Self::Collection(Box::new(cursor)));
                }
                let (batches, _) = super::execute_query_source_in_scope(
                    env, source, ctes, qualify, scope, None, traversal,
                )?;
                Ok(Self::Rows(
                    super::batch::flatten_batches(batches).into_iter(),
                ))
            }
            QuerySource::TableFunction {
                function,
                with_ordinality,
                ..
            } if crate::sql::table_sources::is_series(&function.name) => {
                Ok(Self::Series(Box::new(super::source_series::Cursor::open(
                    env,
                    function,
                    *with_ordinality,
                    scope.visible_to_lateral(),
                    ctes,
                )?)))
            }
            QuerySource::TableFunction {
                function,
                with_ordinality,
                ..
            } if crate::sql::table_sources::is_unnest(&function.name) => {
                Ok(Self::Unnest(super::source_set_function::Cursor::open(
                    env,
                    function,
                    *with_ordinality,
                    scope.visible_to_lateral(),
                    ctes,
                )?))
            }
            QuerySource::Aliased { source, alias, .. } => {
                let memory = env.controls.reserve_query_memory(size_of::<Self>())?;
                let inner = Self::open(env, source, ctes, scope, false, traversal)?;
                let (qualifier, scratch) =
                    super::source_qualification::alias_qualifier(env, alias)?;
                let mut memory = memory;
                memory.try_grow(qualifier.capacity())?;
                drop(scratch);
                Ok(Self::Alias {
                    inner: Box::new(inner),
                    qualified: QualifiedRows::new(&qualifier, memory),
                })
            }
            QuerySource::Join {
                left, right, kind, ..
            } if matches!(kind, JoinKind::Cross | JoinKind::Inner | JoinKind::Left) => {
                let memory =
                    env.controls
                        .reserve_query_memory(cassie_runtime::memory::retained::add(
                            size_of::<JoinCursor<'_>>(),
                            crate::sql::parse_analysis::source_clone_bytes(source, env.controls)?,
                        )?)?;
                let left = Self::open(env, left, ctes, scope, true, traversal.unnamed())?;
                let template = super::source_shape::null_row(env, right, ctes)?;
                Ok(Self::Join(Box::new(JoinCursor {
                    left,
                    right: None,
                    lookup: None,
                    lookup_checked: false,
                    current: None,
                    template,
                    kind: *kind,
                    source: source.clone(),
                    scopes: super::source_join::lateral_scopes(env, scope)?,
                    matched: false,
                    traversal: traversal.unnamed(),
                    _memory: memory,
                })))
            }
            QuerySource::TableFunction { function, .. }
                if function
                    .name
                    .eq_ignore_ascii_case(crate::sql::ast::SELECT_SET_FUNCTIONS) =>
            {
                Self::open_select_set_functions(env, function, ctes, scope, traversal)
            }
            QuerySource::Subquery { select, .. } if select.ctes.is_empty() => {
                Self::open_derived(env, source, ctes, scope, qualify, traversal)
            }
            _ => {
                let (batches, _) = super::execute_query_source_in_scope(
                    env, source, ctes, qualify, scope, None, traversal,
                )?;
                Ok(Self::Rows(
                    super::batch::flatten_batches(batches).into_iter(),
                ))
            }
        }
    }

    fn open_select_set_functions(
        env: &SourceExecutionEnv<'a>,
        function: &crate::sql::ast::FunctionCall,
        ctes: &mut CteContext,
        scope: SourceRowScope<'_>,
        traversal: cassie_storage::adapter::RowTraversal<'_>,
    ) -> Result<Self, QueryError> {
        let mut inputs = Vec::new();
        for argument in &function.args {
            let Expr::Function(call) = argument else {
                return Err(QueryError::General(
                    "invalid SELECT-list set function source".into(),
                ));
            };
            let child = QuerySource::TableFunction {
                name: call.name.clone(),
                function: (**call).clone(),
                lateral: true,
                with_ordinality: false,
                form: None,
            };
            inputs.push(Self::open(
                env,
                &child,
                ctes,
                scope,
                false,
                traversal.unnamed(),
            )?);
        }
        Ok(Self::SelectSetFunctions(inputs))
    }

    fn open_derived(
        env: &SourceExecutionEnv<'a>,
        source: &QuerySource,
        ctes: &mut CteContext,
        scope: SourceRowScope<'_>,
        qualify: bool,
        traversal: cassie_storage::adapter::RowTraversal<'_>,
    ) -> Result<Self, QueryError> {
        let QuerySource::Subquery {
            alias,
            select,
            lateral,
        } = source
        else {
            unreachable!("derived source cursor")
        };
        let outer = if *lateral {
            scope.visible_to_lateral()
        } else {
            scope.enclosing
        };
        let bytes = crate::sql::parse_analysis::select_clone_bytes(select, env.controls)?;
        let mut memory =
            env.controls
                .reserve_query_memory(cassie_runtime::memory::retained::add(
                    bytes,
                    size_of::<QueryCursor<'_>>(),
                )?)?;
        let mut plan = super::plan_inspection::logical_plan_from_select(select);
        crate::planner::logical::rewrite_reserved_id_references(&mut plan, &env.cassie.catalog);
        if crate::sql::pagination::plan_needs_resolution(&plan, env.controls)? {
            let (resolved, reservation) =
                crate::sql::pagination::resolve_plan(&plan, env.params, env.controls)?;
            plan = resolved;
            memory.absorb(reservation);
        }
        if plan.limit_value() != Some(0)
            && super::super::exists_plan::plan_has_unresolved_exists(&plan, env.user_functions)
        {
            let (resolved, reservation) = super::super::exists_plan::resolve_plan_exists(
                &super::ExistsResolutionContext {
                    cassie: env.cassie,
                    session: env.session,
                    binding_context: env.binding_context,
                    cte_context: ctes,
                    user_functions: env.user_functions,
                    params: env.params,
                    parameter_type_oids: env.parameter_type_oids,
                    controls: env.controls,
                    outer_row: outer,
                    subqueries: None,
                },
                &plan,
            )?;
            plan = resolved;
            memory.absorb(reservation);
        }
        let search = SearchFields::for_plan(&plan, env.params);
        if ordinary(&plan, &search) {
            let snippet = super::source_search_context::snippet_context(env, &plan, ctes, &search)?
                .map(Box::new);
            if let Some(row) = outer {
                memory.try_grow(cassie_runtime::memory::retained::add(
                    row.owned_body_bytes()?,
                    row.pending_lookup_bytes()?,
                )?)?;
            }
            memory.try_grow(alias.len())?;
            let input = if plan.limit_value() == Some(0) {
                Self::Empty
            } else {
                Self::open(
                    env,
                    &plan.source,
                    ctes,
                    enclosing_scope(outer),
                    outer.is_some(),
                    if traversal == cassie_storage::adapter::RowTraversal::VisitedRows {
                        traversal
                    } else {
                        super::source_traversal(&plan)
                    },
                )?
            };
            return Ok(Self::Query(Box::new(QueryCursor {
                input,
                plan,
                qualified: QualifiedRows::new(alias, memory),
                outer: outer.cloned(),
                pending: super::projection::OwnedExpanded::untracked(Vec::new()).into_rows(),
                skipped: 0,
                emitted: 0,
                predicate: None,
                snippet,
            })));
        }
        let (batches, _) = super::execute_query_source_in_scope(
            env, source, ctes, qualify, scope, None, traversal,
        )?;
        Ok(Self::Rows(
            super::batch::flatten_batches(batches).into_iter(),
        ))
    }

    fn next(
        &mut self,
        env: &SourceExecutionEnv<'a>,
        ctes: &mut CteContext,
    ) -> Result<Option<BatchRow>, QueryError> {
        env.controls.check_interruption()?;
        match self {
            Self::Collection(cursor) => cursor.next(env),
            Self::Empty => Ok(None),
            Self::Unnest(cursor) => cursor.next(env),
            Self::Series(cursor) => cursor.next(env),
            Self::SelectSetFunctions(inputs) => {
                let mut any = false;
                let mut values = Vec::with_capacity(inputs.len());
                for (index, input) in inputs.iter_mut().enumerate() {
                    let value = input
                        .next(env, ctes)?
                        .and_then(|row| row.entries().first().map(|(_, value)| value.clone()));
                    any |= value.is_some();
                    values.push((
                        crate::sql::table_sources::physical_name(index).into(),
                        value.unwrap_or(Value::Null),
                    ));
                }
                if !any {
                    return Ok(None);
                }
                Ok(Some(BatchRow::from_projected_values(values)))
            }
            Self::Rows(rows) => Ok(rows.next()),
            Self::Alias { inner, qualified } => inner
                .next(env, ctes)?
                .map(|row| qualified.qualify(row))
                .transpose(),
            Self::Join(join) => join.next(env, ctes),
            Self::Query(query) => query.next(env, ctes),
        }
    }
}

impl<'a> QueryCursor<'a> {
    fn next(
        &mut self,
        env: &SourceExecutionEnv<'a>,
        ctes: &mut CteContext,
    ) -> Result<Option<BatchRow>, QueryError> {
        let limit = usize::try_from(self.plan.limit_value().unwrap_or(i64::MAX).max(0))
            .unwrap_or(usize::MAX);
        let offset =
            usize::try_from(self.plan.offset_value().unwrap_or(0).max(0)).unwrap_or(usize::MAX);
        while self.emitted < limit {
            env.controls.check_interruption()?;
            if let Some(row) = self.pending.next() {
                if self.skipped < offset {
                    self.skipped += 1;
                    continue;
                }
                self.emitted += 1;
                return self.qualified.qualify(row).map(Some);
            }
            let Some(row) = self.input.next(env, ctes)? else {
                return Ok(None);
            };
            let batches = filtered(
                env,
                &self.plan,
                ctes,
                vec![row],
                self.outer.as_ref(),
                &mut self.predicate,
                self.snippet.as_deref(),
            )?;
            if batches.iter().all(Vec::is_empty) {
                continue;
            }
            let batches = projected(env, &self.plan, ctes, batches, self.snippet.as_deref())?;
            self.pending = batches.into_rows();
        }
        Ok(None)
    }
}

fn filtered(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
    rows: super::Batch,
    outer: Option<&BatchRow>,
    state: &mut Option<Predicate>,
    snippet: Option<&SearchContext>,
) -> Result<Vec<super::Batch>, QueryError> {
    let mut batches = vec![rows];
    if let Some(outer) = outer {
        batches = super::attach_outer_scope(batches, outer, env.controls)?;
    }
    if state.is_none() {
        *state = Some(
            match super::resolve_plan_filter(&env.plan_env(), plan, ctes) {
                Ok(expression) => {
                    if expression.as_ref().is_some_and(|expr| {
                        super::filter::expression_contains_unresolved_routine_subquery(
                            expr,
                            env.user_functions,
                        )
                    }) {
                        Predicate::Correlated
                    } else {
                        let bytes = expression.as_ref().map_or(Ok(0), |expr| {
                            crate::sql::parse_analysis::expression_clone_bytes(
                                expr,
                                0,
                                env.controls,
                            )
                        })?;
                        Predicate::Ready {
                            expression,
                            _memory: env.controls.reserve_query_memory(bytes)?,
                        }
                    }
                }
                Err(error) => {
                    if !plan.filter.as_ref().is_some_and(|expr| {
                        super::super::exists_correlated::contains_exists_or_routine_subquery(
                            expr,
                            env.user_functions,
                        )
                    }) {
                        return Err(error);
                    }
                    Predicate::Correlated
                }
            },
        );
    }
    let (batches, predicate) = match state.as_ref().expect("initialized source predicate") {
        Predicate::Ready { expression, .. } => (batches, expression.as_ref()),
        Predicate::Correlated => {
            let (batches, _) =
                super::resolve_filter_or_correlate(env, plan, ctes, (batches, false), snippet)?;
            return Ok(batches);
        }
    };
    super::apply_filter_phase(
        batches,
        predicate,
        env.params,
        snippet,
        env.user_functions,
        env.session,
        env.controls,
    )
}

fn projected(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
    batches: Vec<super::Batch>,
    snippet: Option<&SearchContext>,
) -> Result<super::projection::OwnedExpanded, QueryError> {
    if super::super::exists_projection::contains_routine_subquery(
        &plan.projection,
        env.user_functions,
    ) {
        super::exists_projection_phase::apply(env, batches, plan, ctes, snippet)
            .map(super::projection::OwnedExpanded::untracked)
    } else {
        super::apply_projection_phase(
            batches,
            plan,
            env.params,
            snippet,
            env.user_functions,
            env.session,
            env.controls,
        )
    }
}

impl<'a> JoinCursor<'a> {
    fn open_right(
        &mut self,
        env: &SourceExecutionEnv<'a>,
        ctes: &mut CteContext,
        left: &BatchRow,
    ) -> Result<(), QueryError> {
        let QuerySource::Join {
            right: right_source,
            ..
        } = &self.source
        else {
            unreachable!("join cursor specification")
        };
        if !self.lookup_checked {
            self.lookup_checked = true;
            self.lookup =
                super::source_join::PullLookup::select(env, &self.source, left, &self.template)?;
        }
        if let Some(lookup) = &mut self.lookup {
            if !lookup.start(env, right_source, left)? {
                self.lookup = None;
                self.right = None;
            }
        }
        if self.right.is_none()
            && self
                .lookup
                .as_ref()
                .is_none_or(|lookup| lookup.needs_scan())
        {
            let preceding;
            let visible = if let Some(parent) = &self.scopes.1 {
                preceding = super::source_rows::clone_outer_row(left, env.controls)?
                    .with_outer_scope(Arc::clone(parent));
                &preceding
            } else {
                left
            };
            self.right = Some(Cursor::open(
                env,
                right_source,
                ctes,
                SourceRowScope {
                    preceding: Some(visible),
                    ..enclosing_scope(self.scopes.0.as_deref())
                },
                true,
                self.traversal,
            )?);
        }
        Ok(())
    }

    fn next(
        &mut self,
        env: &SourceExecutionEnv<'a>,
        ctes: &mut CteContext,
    ) -> Result<Option<BatchRow>, QueryError> {
        loop {
            env.controls.check_interruption()?;
            if self.current.is_none() {
                let QuerySource::Join { on, .. } = &self.source else {
                    unreachable!("join cursor specification")
                };

                let Some(left) = self.left.next(env, ctes)? else {
                    return Ok(None);
                };
                if matches!(self.kind, JoinKind::Inner | JoinKind::Left)
                    && !super::source_join::left_terms_pass(
                        env,
                        (&self.source, &*ctes),
                        (&left, self.scopes.0.as_ref()),
                        &self.template,
                        on,
                    )?
                {
                    // A failed preserved-side conjunct matches no right row: a left join
                    // null-extends the row without expanding its right side.
                    if matches!(self.kind, JoinKind::Left) {
                        return combine(env, &left, &self.template).map(Some);
                    }
                    continue;
                }
                self.open_right(env, ctes, &left)?;
                self.current = Some(left);
                self.matched = false;
            }
            let left = self.current.as_ref().expect("active left row");
            let joined = if let Some(lookup) = &mut self.lookup {
                let right = &mut self.right;
                lookup
                    .next(env, || right.as_mut().expect("active scan").next(env, ctes))?
                    .map(|right| combine(env, left, right))
                    .transpose()?
            } else {
                self.right
                    .as_mut()
                    .expect("active right cursor")
                    .next(env, ctes)?
                    .map(|right| combine(env, left, &right))
                    .transpose()?
            };
            if let Some(mut joined) = joined {
                let QuerySource::Join { on, .. } = &self.source else {
                    unreachable!("join cursor specification")
                };

                joined.set_outer_scope(self.scopes.0.clone());
                let passes = if self.lookup.is_some() {
                    super::source_join::evaluate_pulled_equality(env, &joined, on)?
                } else {
                    matches!(self.kind, JoinKind::Cross)
                        || matches!(
                            super::super::exists_phase::evaluate(
                                env,
                                ctes,
                                &Subqueries::of(&self.source, []),
                                &joined,
                                on,
                                None
                            )?,
                            super::Value::Bool(true)
                        )
                };
                if passes {
                    self.matched = true;
                    joined.set_outer_scope(None);
                    return Ok(Some(joined));
                }
                continue;
            }
            let unmatched = matches!(self.kind, JoinKind::Left) && !self.matched;
            let result = unmatched
                .then(|| combine(env, left, &self.template))
                .transpose()?;
            self.current = None;
            if self.lookup.is_none() {
                self.right = None;
            }
            if result.is_some() {
                return Ok(result);
            }
        }
    }
}

/// The scope of a source whose query is computed for the row `outer`.
fn enclosing_scope(outer: Option<&BatchRow>) -> SourceRowScope<'_> {
    SourceRowScope {
        enclosing: outer,
        ..SourceRowScope::default()
    }
}

fn combine(
    env: &SourceExecutionEnv<'_>,
    left: &BatchRow,
    right: &BatchRow,
) -> Result<BatchRow, QueryError> {
    let memory = Arc::new(
        env.controls
            .reserve_query_memory(super::source_join::combined_row_bytes(left, right)?)?,
    );
    Ok(super::combine_rows(left, right)?.with_query_memory(Some(memory)))
}

pub(super) fn contains(source: &QuerySource) -> bool {
    match source {
        QuerySource::TableFunction { function, .. } => {
            crate::sql::table_sources::is_generated(&function.name)
        }
        QuerySource::Aliased { source, .. } => contains(source),
        QuerySource::Join { left, right, .. } => contains(left) || contains(right),
        QuerySource::Subquery { select, .. } => contains(&select.source),
        _ => false,
    }
}

fn ordinary(plan: &LogicalPlan, search: &SearchFields) -> bool {
    !super::plan_uses_aggregate(plan)
        && plan.having.is_none()
        && plan.group_by.is_empty()
        && plan.order.is_empty()
        && !plan.distinct
        && plan.distinct_on.is_empty()
        && plan.set.is_none()
        && !plan
            .projection
            .iter()
            .any(|item| matches!(item, crate::sql::ast::SelectItem::WindowFunction { .. }))
        && (!search.needs_corpus() || (plan.limit_value() == Some(0) && search.scored.is_empty()))
}

/// The most rows one pass filters and projects together.
const PULLED_ROWS: usize = 64;

pub(super) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    ctes: &mut CteContext,
    outer: Option<&BatchRow>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if !contains(&plan.source) {
        return Ok(None);
    }
    let search = SearchFields::for_plan(plan, env.params);
    if !ordinary(plan, &search) {
        return Ok(None);
    }
    if plan.limit_value() == Some(0) {
        return Ok(Some(Vec::new()));
    }
    let columns = env
        .columns
        .map(super::source_columns::SourceColumns::for_pulled);
    let env = &SourceExecutionEnv {
        columns: columns.as_ref(),
        ..*env
    };
    let snippet = super::source_search_context::snippet_context(env, plan, ctes, &search)?;
    let mut cursor = Cursor::open(
        env,
        &plan.source,
        ctes,
        enclosing_scope(outer),
        outer.is_some(),
        super::source_traversal(plan),
    )?;
    let offset = usize::try_from(plan.offset_value().unwrap_or(0).max(0)).unwrap_or(usize::MAX);
    let limit =
        usize::try_from(plan.limit_value().unwrap_or(i64::MAX).max(0)).unwrap_or(usize::MAX);
    let cap = limit.min(env.controls.max_result_rows.saturating_add(1));
    let mut skipped = 0;
    let mut output = Vec::new();
    let mut memory = env.controls.reserve_query_memory(0)?;
    let mut predicate = None;
    while output.len() < cap {
        env.controls.check_interruption()?;
        // Every row pulled at once is one this query still needs, so no
        // expression runs for a row past the last one returned.
        let needed = (offset - skipped).saturating_add(cap - output.len());
        let mut rows = Vec::new();
        while rows.len() < needed.min(PULLED_ROWS) {
            let Some(row) = cursor.next(env, ctes)? else {
                break;
            };
            rows.push(row);
        }
        if rows.is_empty() {
            break;
        }
        let batches = filtered(
            env,
            plan,
            ctes,
            rows,
            outer,
            &mut predicate,
            snippet.as_ref(),
        )?;
        if batches.iter().all(Vec::is_empty) {
            continue;
        }
        let batches = projected(env, plan, ctes, batches, snippet.as_ref())?;
        for row in batches.into_rows() {
            if skipped < offset {
                skipped += 1;
                continue;
            }
            if output.len() == cap {
                break;
            }
            memory.try_grow(size_of::<BatchRow>())?;
            output.try_reserve_exact(1).map_err(|error| {
                cassie_runtime::CassieError::ResourceLimit(format!(
                    "unable to retain generated result: {error}"
                ))
            })?;
            output.push(row);
        }
    }
    env.controls.check_interruption()?;
    drop(cursor);
    // The loop stops one row past the cap. A consumer that is not the client result, such as
    // INSERT ... SELECT, must not receive that truncated source as if it were complete.
    if output.len() > env.controls.max_result_rows {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "query result row limit exceeded".to_owned(),
        )
        .into());
    }
    let memory = Arc::new(memory);
    for row in &mut output {
        row.attach_operator_memory(env.controls, Arc::clone(&memory))?;
    }
    Ok(Some(output))
}
