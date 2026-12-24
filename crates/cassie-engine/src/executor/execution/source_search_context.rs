//! Search scoring uses corpus statistics. Snippets need only field analyzers,
//! except when a query asks to expand a prefix or typo against a field's vocabulary.
//! A join does both for each of its relations.
use super::plan_inspection::SearchFields;
use super::{
    filter, load_fulltext_index_options, AnalyzerConfig, Batch, Cassie, CteContext, HashMap,
    HashSet, LogicalPlan, QueryError,
};
use cassie_runtime::controls::QueryMemoryReservation;

#[path = "source_search_relations.rs"]
mod relations;
pub(super) use relations::join_condition_context;
pub(in crate::executor::execution) use relations::{condition_settings, stored_table_context};
#[path = "source_search_write.rs"]
mod write;
pub(in crate::executor::execution) use write::WriteSearch;

pub(super) fn snippet_context(
    env: &super::SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    fields: &SearchFields,
) -> Result<Option<filter::SearchContext>, QueryError> {
    if fields.snippets.is_empty() {
        return Ok(None);
    }
    let joined = relations::contexts(env, &plan.source, &plan.ctes, cte_context, fields, false)?;
    if !joined.is_empty() {
        return Ok(Some(
            filter::SearchContext::default().with_relations(joined),
        ));
    }
    table_snippet_context(env, plan, fields)
}

fn table_snippet_context(
    env: &super::SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    fields: &SearchFields,
) -> Result<Option<filter::SearchContext>, QueryError> {
    if fields.snippets.is_empty() {
        return Ok(None);
    }
    let Some(table) = relations::search_table(env, &plan.source, &plan.ctes)? else {
        return Ok(None);
    };
    let options = load_fulltext_index_options(env.cassie, &table, &fields.snippets)?;
    Ok((!options.field_analyzer.is_empty())
        .then(|| filter::SearchContext::with_analyzers(options.field_analyzer)))
}

type SearchContextWithMemory = (
    Option<filter::SearchContext>,
    Option<QueryMemoryReservation>,
);

pub(super) fn build(
    env: &super::SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    batches: &[Batch],
    text_fields: &[String],
    fields: &SearchFields,
) -> Result<SearchContextWithMemory, QueryError> {
    let statistics = fields.needs_statistics();
    let joined = relations::contexts(
        env,
        &plan.source,
        &plan.ctes,
        cte_context,
        fields,
        statistics,
    )?;
    let joined_fields = joined.keys().cloned().collect::<HashSet<_>>();
    let (context, memory) = source_wide(env, plan, batches, text_fields, fields, &joined_fields)?;
    if joined.is_empty() {
        return Ok((context, memory));
    }
    Ok((
        Some(context.unwrap_or_default().with_relations(joined)),
        memory,
    ))
}

/// The context of the whole source, for the columns that no joined relation
/// answers for.
fn source_wide(
    env: &super::SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    batches: &[Batch],
    text_fields: &[String],
    fields: &SearchFields,
    joined_fields: &HashSet<String>,
) -> Result<SearchContextWithMemory, QueryError> {
    let cassie = env.cassie;
    if fields.scored.is_empty() {
        let context = table_snippet_context(env, plan, fields)?;
        if fields.expanded.is_empty() {
            return Ok((context, None));
        }
        let mut context = context.unwrap_or_default();
        let mut memory = env.controls.reserve_query_memory(0)?;
        for field in fields.expanded.difference(joined_fields) {
            let analyzer = context.analyzer_for_field(field);
            for row in batches.iter().flatten() {
                env.controls.check_interruption()?;
                let Some(text) = row.get(field).and_then(crate::types::Value::as_str) else {
                    continue;
                };
                let _scratch = env.controls.reserve_query_memory(
                    super::super::scored::tokenized_text_upper_bound(text, &analyzer),
                )?;
                context.add_snippet_terms(field, analyzer.analyze(text), &mut memory)?;
            }
        }
        return Ok((Some(context), Some(memory)));
    }
    let requested = fields.scored.union(&fields.snippets).cloned().collect();
    let options = match relations::search_table(env, &plan.source, &plan.ctes)? {
        Some(table) => table_search_options(cassie, &table, &requested)?,
        None => SearchContextOptions::default(),
    };
    cassie
        .runtime
        .record_fulltext_row_scan_fallback("authoritative_row_scan");
    Ok((
        Some(filter::SearchContext::from_rows(
            batches.iter().flatten(),
            text_fields,
            &options.boost,
            &options.k1,
            &options.b,
            &options.analyzer,
        )),
        None,
    ))
}

#[derive(Default)]
struct SearchContextOptions {
    boost: HashMap<String, f64>,
    k1: HashMap<String, f64>,
    b: HashMap<String, f64>,
    analyzer: HashMap<String, AnalyzerConfig>,
}

fn table_search_options(
    cassie: &Cassie,
    table: &str,
    fulltext_fields: &HashSet<String>,
) -> Result<SearchContextOptions, QueryError> {
    let mut field_boost = HashMap::with_capacity(cassie.catalog.text_fields(table).len());
    for field in cassie.catalog.text_fields(table) {
        if let Some(value) = cassie.catalog.get_field_boost(table, &field) {
            field_boost.insert(
                crate::sql::ColumnIdentifierPath::stored_field_key(&field),
                f64::from(value),
            );
        }
    }

    let index_options = load_fulltext_index_options(cassie, table, fulltext_fields)?;
    for (field, value) in index_options.field_boost {
        field_boost.insert(field, value);
    }

    Ok(SearchContextOptions {
        boost: field_boost,
        k1: index_options.field_k1,
        b: index_options.field_b,
        analyzer: index_options.field_analyzer,
    })
}
