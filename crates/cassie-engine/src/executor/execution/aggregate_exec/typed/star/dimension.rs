use super::{
    filter, missing_key, qualify, Edge, HashJoinBuild, QueryError, Relation, SearchContext,
    SourceExecutionEnv, TypedBatch, TypedScanStream, DEFAULT_BATCH_SIZE,
};
use crate::runtime::finished_inputs::{DimensionCapture, DimensionInput};

pub(super) fn build<'a>(
    env: &SourceExecutionEnv<'_>,
    edges: &'a [Edge],
    dimensions: &'a [Dimension<'_>],
) -> Result<Vec<(HashJoinBuild<'a>, &'a str)>, QueryError> {
    let mut builds = Vec::with_capacity(edges.len());
    for (edge, dimension) in edges.iter().zip(dimensions) {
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
    Ok(builds)
}

pub(super) struct Dimension<'a> {
    pub(super) batch: TypedBatch,
    _input: Option<DimensionInput>,
    capture: Option<DimensionCapture<'a>>,
}

impl Dimension<'_> {
    pub(super) fn publish(&self) {
        if let Some(capture) = &self.capture {
            capture.publish();
        }
    }
}

pub(super) fn load<'a>(
    env: &SourceExecutionEnv<'a>,
    stream: &mut TypedScanStream<'_>,
    relation: &Relation,
    search: Option<&SearchContext>,
) -> Result<Dimension<'a>, QueryError> {
    let runtime = &env.cassie.runtime;
    let cache = &runtime.finished_inputs;
    let version = if runtime.can_retain_inputs(env.controls) {
        stream.prepare_finished_input()
    } else {
        None
    };
    let mut parts = Vec::new();
    if let Some(key) = version {
        if let Some(mut input) = cache.lookup_dimension(key, stream.input_schema(), env.controls)? {
            let mut index = 0;
            while let Some(page) = input.page(index, env.controls)? {
                let survives = select(env, relation, search, page, &mut parts)?;
                input.finish_page(index, survives);
                index += 1;
            }
            let borrows = parts.len() == 1;
            let batch = assemble(env, relation, parts)?;
            return Ok(Dimension {
                batch,
                _input: borrows.then_some(input),
                capture: None,
            });
        }
    }

    let mut capture = version.and_then(|key| runtime.capture_dimension(key, env.controls));
    let mut rows = 0;
    loop {
        let batch = if capture.is_some() {
            let (page, proven) = stream.next_dimension_page()?;
            if !proven {
                capture = None;
            }
            page
        } else {
            stream.next_batch_bounded(DEFAULT_BATCH_SIZE)?
        };
        let Some(batch) = batch else { break };
        if let Some(candidate) = &mut capture {
            if !candidate.append(&batch, env.controls) {
                capture = None;
            }
        }
        rows += batch.len();
        select(env, relation, search, &batch, &mut parts)?;
    }
    relation.record_scan(env, rows);
    cache.record_dimension_rows(rows);
    Ok(Dimension {
        batch: assemble(env, relation, parts)?,
        _input: None,
        capture,
    })
}

fn select(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation,
    search: Option<&SearchContext>,
    batch: &TypedBatch,
    parts: &mut Vec<TypedBatch>,
) -> Result<bool, QueryError> {
    let batch = qualify(env, batch, relation)?;
    let batch = filter(env, batch, relation.filter.first(), search)?;
    if batch.len() == 0 {
        return Ok(false);
    }
    parts.push(batch);
    Ok(true)
}

fn assemble(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation,
    mut parts: Vec<TypedBatch>,
) -> Result<TypedBatch, QueryError> {
    if parts.len() == 1 {
        return Ok(parts.remove(0));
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
    TypedBatch::concat_dimension(env.controls, &schema, &parts)
}
