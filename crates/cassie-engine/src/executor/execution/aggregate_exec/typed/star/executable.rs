//! Immutable preparation for an original shared top-level scalar star plan.
use super::{
    check_controls, reserve_specs, BatchRow, LogicalPlan, QueryError, SourceExecutionEnv, Star,
};
use crate::executor::execution::source::{excludes_anchor, selective_first_relation_rows};
use crate::executor::plan_work::Work;
use crate::planner::physical::PhysicalPlan;
use crate::runtime::RuntimeState;
use cassie_binder::BindingContext;
use std::sync::{Arc, Weak};

mod footprint;

struct Binding {
    owner: Weak<PhysicalPlan>,
    runtime: Weak<RuntimeState>,
    database: String,
    path: Vec<String>,
    default_database: Option<String>,
    scoped: bool,
    oids: Vec<i32>,
}

struct Executable {
    binding: Binding,
    star: Star,
    bytes: usize,
}

fn context(env: &SourceExecutionEnv<'_>) -> Option<BindingContext> {
    let session = env.session?;
    if env.binding_context.is_some()
        || env.controls.pauses_aggregate_input()
        || !env.user_functions.is_empty()
        || env.params.len() != env.parameter_type_oids.len()
        || env.parameter_type_oids.contains(&0)
        || session.used_temporary_schema().is_some()
        || session.transaction_catalog_overlay().is_some()
        || session.is_transaction_active() && !session.implicit_read_is_shareable()
        || env.cassie.catalog_owner.is_some()
        || !env
            .cassie
            .catalog
            .shares_state_with(&env.cassie.publication_catalog)
    {
        return None;
    }
    let context = env.cassie.binding_context_for_session(Some(session));
    if !context.older_definitions.is_empty() {
        return None;
    }
    Some(context)
}

impl Binding {
    fn new(
        env: &SourceExecutionEnv<'_>,
        owner: &Arc<PhysicalPlan>,
        context: BindingContext,
    ) -> Self {
        Self {
            owner: Arc::downgrade(owner),
            runtime: Arc::downgrade(&env.cassie.runtime),
            database: context.database,
            path: context.search_path,
            default_database: context.unqualified_database,
            scoped: context.enforce_database_scope,
            oids: env.parameter_type_oids.to_vec(),
        }
    }

    fn matches(
        &self,
        env: &SourceExecutionEnv<'_>,
        owner: &Arc<PhysicalPlan>,
        context: &BindingContext,
    ) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|plan| Arc::ptr_eq(&plan, owner))
            && self
                .runtime
                .upgrade()
                .is_some_and(|runtime| Arc::ptr_eq(&runtime, &env.cassie.runtime))
            && self.database == context.database
            && self.path == context.search_path
            && self.default_database == context.unqualified_database
            && self.scoped == context.enforce_database_scope
            && self.oids == env.parameter_type_oids
    }
}

fn run(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    star: &Star,
    excluded: bool,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    check_controls(env.controls)?;
    let index = Work::start();
    let selected = if excluded {
        index.finish("anchor", "excluded", 0);
        None
    } else {
        let rows = selective_first_relation_rows(env, plan);
        index.finish("anchor", if rows.is_ok() { "checked" } else { "error" }, 0);
        rows?
    };
    let work = Work::start();
    let result = star.execute(env, selected.as_ref());
    work.finish(
        "execute",
        match &result {
            Ok(Some(_)) => "served",
            Ok(None) => "declined",
            Err(_) => "error",
        },
        0,
    );
    result
}

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    owner: Option<&Arc<PhysicalPlan>>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let work = Work::start();
    let revision = env.cassie.catalog.binding_revision();
    let eligible = owner.and_then(|owner| context(env).map(|context| (owner, context)));
    if let Some((owner, context)) = &eligible {
        if let Some(kept) = owner.execution_memo.get::<Executable>(revision) {
            if kept.binding.matches(env, owner, context) {
                work.finish("memo", "hit", kept.bytes);
                let _memory = reserve_specs(env, plan)?;
                if !kept.star.join.reads_statement_snapshot(env)? {
                    return Ok(None);
                }
                return run(env, plan, &kept.star, true);
            }
            work.finish("memo", "stale", 0);
            return prepare(env, plan, None, revision);
        }
    }
    if eligible.is_none() {
        work.finish("memo", "context", 0);
    }
    prepare(env, plan, eligible, revision)
}

fn prepare(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    eligible: Option<(&Arc<PhysicalPlan>, BindingContext)>,
    revision: u64,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let work = Work::start();
    let prepared = Star::plan(env, plan);
    if prepared.is_err() {
        work.finish("prepare", "error", 0);
        return prepared.map(|_| None);
    }
    let Some((mut star, _memory)) = prepared? else {
        work.finish("prepare", "declined", 0);
        return Ok(None);
    };
    let snapshot = star.join.reads_statement_snapshot(env);
    if snapshot.is_err() {
        work.finish("prepare", "error", 0);
        return snapshot.map(|_| None);
    }
    if !snapshot? {
        work.finish("prepare", "declined", 0);
        return Ok(None);
    }
    let search = star.search_settings(env);
    if search.is_err() {
        work.finish("prepare", "error", 0);
        return search.map(|_| None);
    }
    star.join.search = search?;
    work.finish("prepare", "built", 0);

    let Some((owner, context)) = eligible else {
        return run(env, plan, &star, false);
    };
    let work = Work::start();
    let join = &star.join;
    if join.edges.len() != 2
        || !join.joined_filter.is_empty()
        || join.search.is_some()
        || crate::executor::plan_needs_user_functions(plan)
        || join
            .relations
            .iter()
            .any(|relation| relation.collection.contains("pg_temp"))
    {
        work.finish("memo", "shape", 0);
        return run(env, plan, &star, false);
    }
    if !excludes_anchor(plan, &join.relations[0].qualifier) {
        work.finish("memo", "anchor", 0);
        return run(env, plan, &star, false);
    }
    if !join.relations[0].filter.is_empty() {
        work.finish("memo", "shape", 0);
        return run(env, plan, &star, false);
    }
    let binding = Binding::new(env, owner, context);
    for relation in &mut star.join.relations {
        relation
            .schema
            .fields
            .retain(|field| relation.fields.contains(&field.name));
        relation.schema.fields.shrink_to_fit();
    }
    let Some(bytes) = footprint::measure(env.controls, &star, &binding) else {
        work.finish("memo", "size", 0);
        return run(env, plan, &star, false);
    };
    star.inputs = Some(super::super::shared::Inputs::prepare(
        &star.bind(),
        env.controls,
    ));
    work.finish("memo", "admission", 0);
    let result = run(env, plan, &star, true)?;
    let work = Work::start();
    if result.is_none() || env.cassie.catalog.binding_revision() != revision {
        work.finish("memo", "stale", 0);
        return Ok(result);
    }
    let executable = Arc::new(Executable {
        star,
        binding,
        bytes,
    });
    owner.execution_memo.set(revision, Arc::clone(&executable));
    if owner
        .execution_memo
        .get::<Executable>(revision)
        .is_some_and(|kept| Arc::ptr_eq(&kept, &executable))
    {
        work.finish("memo", "installed", bytes);
    } else {
        work.finish("memo", "race", 0);
    }
    Ok(result)
}
