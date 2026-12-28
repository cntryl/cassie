//! Recursive callback path retained as the comparison oracle.
use super::{
    missing_key, Expr, HashJoinBuild, KeyedSet, QueryError, Relation, SearchContext,
    SourceExecutionEnv, TypedBatch,
};

/// Folds one batch through the remaining dimension probes into `leaf`.
/// `joined_filter` is the filter of the joined rows and what it searches with.
pub(super) fn fold(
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

pub(super) fn qualify(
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

pub(super) fn filter(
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
