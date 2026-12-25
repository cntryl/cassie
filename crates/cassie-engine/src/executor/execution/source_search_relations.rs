//! The search settings and statistics of each joined relation. A joined column
//! searches with its table's index options and scores against its own relation,
//! as a query of that relation alone does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use cassie_storage::adapter::RowDecode;

use super::super::plan_inspection::SearchFields;
use super::super::source_shape::{null_row, unaliased};
use super::super::source_view::view_source_plan;
use super::super::{execute_query_source, CteContext, SourceExecutionEnv};
use super::{table_search_options, QueryError, SearchContextOptions};
use crate::executor::batch::BatchRow;
use crate::executor::filter::{SearchContext, SearchStatistics};
use crate::executor::scan;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, IdentifierPath, QuerySource, QueryStatement, SelectItem,
};
use crate::sql::ColumnIdentifierPath;

/// The most views a searched column is followed through.
const MAX_VIEW_DEPTH: usize = 32;

/// A joined relation whose columns are those of a table.
struct Relation<'a> {
    source: &'a QuerySource,
    template: BatchRow,
}

/// Find the stored column that a projection passes through. The visible
/// output name is used only to choose a slot, never as an index key.
fn projected_column<'a>(items: &'a [SelectItem], field: &'a str) -> Option<&'a str> {
    for item in items {
        if ColumnIdentifierPath::reference_matches_stored(field, &item.output_name()) {
            return match item {
                SelectItem::Column { name, .. } => Some(name),
                _ => None,
            };
        }
    }
    items
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
        .then_some(field)
}

fn origin(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    reference: &str,
    depth: usize,
) -> Result<Option<(String, String)>, QueryError> {
    if depth >= MAX_VIEW_DEPTH {
        return Ok(None);
    }
    let field = ColumnIdentifierPath::reference_field_key(reference);
    match source {
        QuerySource::Collection(name) => {
            if let Some(view) = env.cassie.catalog.get_view(name) {
                let parsed = env
                    .cassie
                    .parse_statement_for_session(env.session, &view.query)
                    .map_err(|error| QueryError::General(error.to_string()))?;
                let plan = view_source_plan(env, &parsed, &view)?;
                if plan.set.is_some() {
                    return Ok(None);
                }
                let Some(column) = projected_column(&plan.projection, &field) else {
                    return Ok(None);
                };
                return origin(env, &plan.source, &plan.ctes, column, depth + 1);
            }
            let stored = env.cassie.catalog.get_schema(name).and_then(|schema| {
                schema.fields.into_iter().find(|entry| {
                    ColumnIdentifierPath::reference_matches_stored(&field, &entry.name)
                })
            });
            Ok(stored.map(|entry| {
                (
                    name.to_string(),
                    ColumnIdentifierPath::stored_field_key(&entry.name),
                )
            }))
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            origin(env, source, ctes, &field, depth + 1)
        }
        QuerySource::Join { left, right, .. } => {
            let mut matches = Vec::new();
            for side in [left.as_ref(), right.as_ref()] {
                if let Ok(path) = ColumnIdentifierPath::parse(reference) {
                    if path.is_qualified() {
                        let mut names = HashSet::new();
                        super::super::super::subquery_runs::source_qualifiers(side, &mut names);
                        if !super::super::super::subquery_runs::spells(
                            &names,
                            &super::super::super::subquery_runs::written_qualifier(&path),
                        ) {
                            continue;
                        }
                    }
                }
                if let Some(column) = origin(env, side, ctes, &field, depth + 1)? {
                    matches.push(column);
                }
            }
            Ok(if matches.len() == 1 {
                matches.pop()
            } else {
                None
            })
        }
        QuerySource::Subquery { select, .. } if select.set.is_none() => {
            let Some(column) = projected_column(&select.projection, &field) else {
                return Ok(None);
            };
            let nested = if select.ctes.is_empty() {
                ctes
            } else {
                &select.ctes
            };
            origin(env, &select.source, nested, column, depth + 1)
        }
        QuerySource::Cte(name) => {
            let Some(index) = ctes.iter().position(|cte| cte.name == *name) else {
                return Ok(None);
            };
            let CteQuery::Simple(statement) = &ctes[index].query else {
                return Ok(None);
            };
            let QueryStatement::Select(select) = &statement.statement else {
                return Ok(None);
            };
            if select.set.is_some() {
                return Ok(None);
            }
            let Some(column) = projected_column(&select.projection, &field) else {
                return Ok(None);
            };
            origin(env, &select.source, &ctes[..index], column, depth + 1)
        }
        _ => Ok(None),
    }
}

pub(super) fn options(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    references: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<SearchContextOptions, QueryError> {
    let mut result = SearchContextOptions::default();
    for reference in references {
        let reference = reference.as_ref();
        let Some((table, stored)) = origin(env, source, ctes, reference, 0)? else {
            continue;
        };
        let visible = ColumnIdentifierPath::reference_field_key(reference);
        let mut settings =
            table_search_options(env.cassie, &table, &HashSet::from([stored.clone()]))?;
        if let Some(value) = settings.analyzer.remove(&stored) {
            result.analyzer.insert(visible.clone(), value);
        }
        for (target, source) in [
            (&mut result.boost, &settings.boost),
            (&mut result.k1, &settings.k1),
            (&mut result.b, &settings.b),
        ] {
            if let Some(value) = source.get(&stored) {
                target.insert(visible.clone(), *value);
            }
        }
    }
    Ok(result)
}

/// The context of each searched column of a join, keyed by the column as
/// written. Empty for a source that is not a join.
pub(super) fn contexts(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    cte_context: &mut CteContext,
    fields: &SearchFields,
    statistics: bool,
) -> Result<HashMap<String, Arc<SearchContext>>, QueryError> {
    let mut contexts = HashMap::new();
    if fields.references.is_empty() || !matches!(source, QuerySource::Join { .. }) {
        return Ok(contexts);
    }
    let env = &SourceExecutionEnv {
        columns: None,
        ..*env
    };
    let mut relations = Vec::new();
    collect(env, source, cte_context, &mut relations)?;
    let mut searched = BTreeMap::<usize, Vec<&String>>::new();
    for reference in &fields.references {
        let mut owners = relations
            .iter()
            .enumerate()
            .filter(|(_, relation)| owns(&relation.template, reference));
        if let (Some((position, _)), None) = (owners.next(), owners.next()) {
            searched.entry(position).or_default().push(reference);
        }
    }
    for (position, references) in searched {
        let relation = &relations[position];
        let settings = options(env, relation.source, ctes, &references)?;
        let context = Arc::new(context_with_options(
            env,
            relation.source,
            cte_context,
            &references,
            statistics,
            settings,
        )?);
        for reference in references {
            contexts.insert(reference.clone(), Arc::clone(&context));
        }
    }
    Ok(contexts)
}

/// The settings of each column that a condition over `source` searches without
/// statistics, keyed by the column as written.
pub(in crate::executor::execution) fn condition_settings(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    cte_context: &mut CteContext,
    fields: &SearchFields,
) -> Result<HashMap<String, Arc<SearchContext>>, QueryError> {
    if matches!(source, QuerySource::Join { .. }) {
        return contexts(env, source, ctes, cte_context, fields, false);
    }
    let references = fields.references.iter().collect::<Vec<_>>();
    let settings = options(env, source, ctes, &references)?;
    let context = context_with_options(env, source, cte_context, &references, false, settings)?;
    let context = Arc::new(context);
    Ok(references
        .into_iter()
        .map(|reference| (reference.clone(), Arc::clone(&context)))
        .collect())
}

/// The search context of a join condition, which is checked while its
/// relations are joined.
pub(in crate::executor::execution) fn join_condition_context(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    on: &Expr,
    cte_context: &mut CteContext,
) -> Result<Option<SearchContext>, QueryError> {
    let fields = SearchFields::for_expression(on, env.params);
    if !fields.uses_search() {
        return Ok(None);
    }
    let statistics = fields.needs_statistics();
    let relations = contexts(env, source, &[], cte_context, &fields, statistics)?;
    Ok(Some(SearchContext::default().with_relations(relations)))
}

fn collect<'a>(
    env: &SourceExecutionEnv<'_>,
    source: &'a QuerySource,
    cte_context: &mut CteContext,
    relations: &mut Vec<Relation<'a>>,
) -> Result<(), QueryError> {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect(env, left, cte_context, relations)?;
            collect(env, right, cte_context, relations)
        }
        // Renamed columns, samples and lateral sources cannot be read again as
        // they are.
        QuerySource::Aliased { column_aliases, .. } if !column_aliases.is_empty() => Ok(()),
        QuerySource::TableSample { .. } | QuerySource::Subquery { lateral: true, .. } => Ok(()),
        _ => {
            if matches!(
                unaliased(source),
                QuerySource::Collection(_) | QuerySource::Subquery { .. } | QuerySource::Cte(_)
            ) {
                let template = null_row(env, source, cte_context)?;
                relations.push(Relation { source, template });
            }
            Ok(())
        }
    }
}

/// Whether the relation of `template` has the column that `reference` names.
fn owns(template: &BatchRow, reference: &str) -> bool {
    let declares = |name: &str| {
        template.entries().iter().any(|(key, _)| key == name)
            || template.aliases().iter().any(|(alias, _)| alias == name)
    };
    let Ok(column) = ColumnIdentifierPath::parse(reference) else {
        return declares(reference);
    };
    let mut candidates = column.row_lookup_candidates();
    // Every relation with the field answers to its bare name, so a qualified
    // reference has to match with a qualifier.
    if column.is_qualified() {
        candidates.pop();
    }
    declares(reference) || candidates.iter().any(|candidate| declares(candidate))
}

/// The settings of the columns of `source`, whose full-text indexes are those
/// of `table`.
pub(super) fn relation_context(
    env: &SourceExecutionEnv<'_>,
    (source, table): (&QuerySource, &str),
    cte_context: &mut CteContext,
    references: &[&String],
    statistics: bool,
) -> Result<SearchContext, QueryError> {
    let fields = references
        .iter()
        .map(|reference| ColumnIdentifierPath::reference_field_key(reference))
        .collect::<HashSet<_>>();
    let options = table_search_options(env.cassie, table, &fields)?;
    context_with_options(env, source, cte_context, references, statistics, options)
}

pub(super) fn context_with_options(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    cte_context: &mut CteContext,
    references: &[&String],
    statistics: bool,
    options: SearchContextOptions,
) -> Result<SearchContext, QueryError> {
    if !statistics {
        return Ok(SearchStatistics::new(
            &[],
            &options.boost,
            &options.k1,
            &options.b,
            &options.analyzer,
        )
        .finish());
    }
    let text_fields = references
        .iter()
        .map(|reference| ColumnIdentifierPath::reference_field_key(reference))
        .collect::<Vec<_>>();
    if let QuerySource::Collection(name) = unaliased(source) {
        if let Some(context) = stored_table_statistics(env, name, &text_fields, &options)? {
            return Ok(context);
        }
    }
    let (batches, _) =
        execute_query_source(env, unaliased(source), cte_context, false, None, None)?;
    let mut statistics = SearchStatistics::new(
        &text_fields,
        &options.boost,
        &options.k1,
        &options.b,
        &options.analyzer,
    );
    let mut vocabulary_memory = env.controls.reserve_query_memory(0)?;
    for row in batches.iter().flatten() {
        vocabulary_memory.try_grow(statistics.add(row))?;
    }
    Ok(statistics.finish().with_memory(vocabulary_memory))
}

/// The settings of the `references` that an aggregate searches in the stored
/// table `table`, which it reads without holding its rows.
pub(in crate::executor::execution) fn stored_table_context(
    env: &SourceExecutionEnv<'_>,
    table: &str,
    references: &[&String],
    statistics: bool,
) -> Result<SearchContext, QueryError> {
    let source =
        QuerySource::Collection(IdentifierPath::parse(table).map_err(QueryError::General)?);
    let mut ctes = CteContext::new();
    relation_context(env, (&source, table), &mut ctes, references, statistics)
}

/// The statistics of a stored table, whose rows are read one at a time with
/// only the searched columns: a write must not hold the whole table to score
/// one row. `None` for a relation that has to be run as a query.
fn stored_table_statistics(
    env: &SourceExecutionEnv<'_>,
    table: &str,
    text_fields: &[String],
    options: &SearchContextOptions,
) -> Result<Option<SearchContext>, QueryError> {
    let catalog = &env.cassie.catalog;
    if catalog.get_view(table).is_some() || catalog.get_materialized_projection(table).is_some() {
        return Ok(None);
    }
    let Some(schema) = catalog.get_schema(table) else {
        return Ok(None);
    };
    // The decoder reads a name as a reference, which finds capitals and dots
    // only in quotes.
    let searched = schema
        .fields
        .iter()
        .map(|field| ColumnIdentifierPath::stored_field_key(&field.name))
        .filter(|field| text_fields.contains(field))
        .collect::<Vec<_>>();
    if searched.is_empty() {
        return Ok(None);
    }
    let decode = RowDecode::ProjectedHistorical(searched.clone());
    let Some(mut cursor) = env
        .cassie
        .open_session_row_cursor(env.session, table, decode, env.controls)
        .map_err(QueryError::from)?
    else {
        return Ok(None);
    };
    let template = scan::RowTemplate::projected(&searched, Some(&schema));
    let _template_memory = env
        .controls
        .reserve_query_memory(template.shared_bytes()?)?;
    let mut statistics = SearchStatistics::new(
        text_fields,
        &options.boost,
        &options.k1,
        &options.b,
        &options.analyzer,
    );
    let mut vocabulary_memory = env.controls.reserve_query_memory(0)?;
    let mut rows = 0usize;
    while let Some(document) = cursor
        .next_accounted_document(&env.cassie.midge, env.controls)
        .map_err(QueryError::from)?
    {
        let (_row_memory, row) = scan::own_document(document.document(), &template, env.controls)?;
        vocabulary_memory.try_grow(statistics.add(&row))?;
        rows += 1;
    }
    env.cassie
        .runtime
        .record_statement_storage_access(env.controls, "data", false, true);
    env.cassie
        .runtime
        .record_read_path_collection_scan(table, schema.fields.len(), rows);
    Ok(Some(statistics.finish().with_memory(vocabulary_memory)))
}
