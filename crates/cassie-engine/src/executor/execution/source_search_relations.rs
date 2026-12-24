//! The search settings and statistics of each joined relation. A joined column
//! searches with its table's index options and scores against its own relation,
//! as a query of that relation alone does.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::super::fulltext_options::{fulltext_base_collection, passes_columns_through};
use super::super::plan_inspection::SearchFields;
use super::super::source_shape::{null_row, unaliased};
use super::super::source_view::view_source_plan;
use super::super::{execute_query_source, CteContext, SourceExecutionEnv};
use super::{table_search_options, QueryError};
use crate::executor::batch::BatchRow;
use crate::executor::filter::SearchContext;
use crate::sql::ast::{CommonTableExpression, Expr, QuerySource, QueryStatement};
use crate::sql::ColumnIdentifierPath;

/// The most views a searched column is followed through.
const MAX_VIEW_DEPTH: usize = 32;

/// A joined relation whose columns are those of a table.
struct Relation<'a> {
    source: &'a QuerySource,
    table: String,
    template: BatchRow,
}

/// The table whose full-text indexes the columns of `source` search with: the
/// source itself, or the table whose columns a view, derived table or CTE
/// passes through.
pub(super) fn search_table(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    ctes: &[CommonTableExpression],
) -> Result<Option<String>, QueryError> {
    let mut table = fulltext_base_collection(source, ctes).map(str::to_owned);
    for _ in 0..MAX_VIEW_DEPTH {
        let Some(view) = table
            .as_deref()
            .and_then(|name| env.cassie.catalog.get_view(name))
        else {
            return Ok(table);
        };
        let parsed = env
            .cassie
            .parse_statement_for_session(env.session, &view.query)
            .map_err(|error| QueryError::General(error.to_string()))?;
        let QueryStatement::Select(select) = &parsed.statement else {
            return Ok(None);
        };
        if select.set.is_some() || !passes_columns_through(&select.projection) {
            return Ok(None);
        }
        let plan = view_source_plan(env, &parsed, &view)?;
        table = fulltext_base_collection(&plan.source, &plan.ctes).map(str::to_owned);
    }
    Ok(None)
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
) -> Result<HashMap<String, SearchContext>, QueryError> {
    let mut contexts = HashMap::new();
    if fields.references.is_empty() || !matches!(source, QuerySource::Join { .. }) {
        return Ok(contexts);
    }
    let env = &SourceExecutionEnv {
        columns: None,
        ..*env
    };
    let mut relations = Vec::new();
    collect(env, source, ctes, cte_context, &mut relations)?;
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
        let context = relation_context(
            env,
            (relation.source, &relation.table),
            cte_context,
            &references,
            statistics,
        )?;
        for reference in references {
            contexts.insert(reference.clone(), context.clone());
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
) -> Result<HashMap<String, SearchContext>, QueryError> {
    if matches!(source, QuerySource::Join { .. }) {
        return contexts(env, source, ctes, cte_context, fields, false);
    }
    let Some(table) = search_table(env, source, ctes)? else {
        return Ok(HashMap::new());
    };
    let references = fields.references.iter().collect::<Vec<_>>();
    let context = relation_context(env, (source, &table), cte_context, &references, false)?;
    Ok(references
        .into_iter()
        .map(|reference| (reference.clone(), context.clone()))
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
    ctes: &[CommonTableExpression],
    cte_context: &mut CteContext,
    relations: &mut Vec<Relation<'a>>,
) -> Result<(), QueryError> {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect(env, left, ctes, cte_context, relations)?;
            collect(env, right, ctes, cte_context, relations)
        }
        // Renamed columns, samples and lateral sources cannot be read again as
        // they are.
        QuerySource::Aliased { column_aliases, .. } if !column_aliases.is_empty() => Ok(()),
        QuerySource::TableSample { .. } | QuerySource::Subquery { lateral: true, .. } => Ok(()),
        _ => {
            if let Some(table) = search_table(env, source, ctes)? {
                let template = null_row(env, source, cte_context)?;
                relations.push(Relation {
                    source,
                    table,
                    template,
                });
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
    if !statistics {
        return Ok(SearchContext::with_analyzers(options.analyzer));
    }
    let (batches, _) =
        execute_query_source(env, unaliased(source), cte_context, false, None, None)?;
    let text_fields = fields.into_iter().collect::<Vec<_>>();
    Ok(SearchContext::from_rows(
        batches.iter().flatten(),
        &text_fields,
        &options.boost,
        &options.k1,
        &options.b,
        &options.analyzer,
    ))
}
