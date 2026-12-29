use super::{
    projection, BatchRow, IndexMeta, PreparedScalarIndexScan, QueryError, Relation, Seek,
    SourceExecutionEnv,
};
use cassie_storage::adapter::QueryStorageRequest;

pub(super) fn visit_index(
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

pub(super) fn visit_index_hits(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    (index, prepared): (&IndexMeta, &std::cell::OnceCell<PreparedScalarIndexScan>),
    seek: Seek,
    mut visit: impl FnMut(&str, projection::Hit<'_>) -> Result<(), QueryError>,
) -> Result<usize, QueryError> {
    let _key_memory = env.controls.reserve_query_memory(seek.scratch_bytes())?;
    let mut entries = 0;
    if prepared.get().is_none() {
        let resolved = env.cassie.midge.prepare_scalar_index_scan(index)?;
        prepared.get_or_init(|| resolved);
    }
    let prepared = prepared
        .get()
        .ok_or_else(|| QueryError::General("prepared join index scan is missing".to_owned()))?;
    let controls = env.controls.storage_request();
    let mut accept = |id: &str| {
        entries += 1;
        relation.read_indexed(env, id, |hit| visit(id, hit))?;
        Ok::<_, QueryError>(true)
    };
    if let Seek::Equality(key) = seek {
        env.cassie
            .midge
            .visit_prepared_scalar_integer_ids(prepared, key, &controls, accept)?;
    } else {
        #[cfg(test)]
        super::compact_tests::owned_request();
        env.cassie.midge.visit_prepared_scalar_index_ids(
            prepared,
            &seek.request(),
            &controls,
            |id| {
                #[cfg(test)]
                super::compact_tests::owned_id();
                accept(&id)
            },
        )?;
    }
    seek.record(env, relation, index, entries);
    Ok(entries)
}
