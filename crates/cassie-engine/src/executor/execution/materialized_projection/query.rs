use super::{
    catalog, virtual_views, BatchRow, Cassie, FunctionMeta, HashMap, ProjectionBuildPlan,
    QueryError, QueryStatement, Schema,
};
use crate::app::CassieSession;
use crate::types::{char_text::canonical_char_text, Value};
use cassie_core::catalog::projection::ProjectionSourceGeneration;
use cassie_maintenance::projections::output_names;
use cassie_maintenance::projections::references::functions_in_select;
use std::collections::BTreeMap;

/// Resolve the SQL definition while the creating session's scope is still
/// available. Rebinding the stored text also checks the refresh path before
/// the view or any of its rows can be published.
pub(super) fn prepare_definition(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    query: &str,
    listed: &[String],
    build: &mut ProjectionBuildPlan,
    is_view: bool,
) -> Result<String, QueryError> {
    if !is_view {
        return Ok(query.to_owned());
    }
    let stored = stored_query(cassie, context, query, &build.schema)?;
    if stored != query {
        // The words alone do not tell every relation from a column, as in
        // `extract(year FROM t)`. Such a query keeps its text, and its record
        // names the relations that it reads.
        let Ok(rebound) = plan_projection_query(cassie, &stored, None, context) else {
            return finish_definition(cassie, context, query, listed, build, query.to_owned());
        };
        if rebound.source_collections != build.source_collections
            || rebound.schema.fields.len() != build.schema.fields.len()
            || rebound
                .schema
                .fields
                .iter()
                .zip(&build.schema.fields)
                .any(|(new, old)| new.name != old.name || new.data_type != old.data_type)
        {
            return Err(QueryError::General(
                "materialized view definition changed while binding its sources".into(),
            ));
        }
    }
    finish_definition(cassie, context, query, listed, build, stored)
}

/// Names the output columns of the view and returns the text it is stored with.
fn finish_definition(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    query: &str,
    listed: &[String],
    build: &mut ProjectionBuildPlan,
    stored: String,
) -> Result<String, QueryError> {
    let names = leading_column_names(cassie, context, query, listed, &build.schema)?;
    if names.is_empty() {
        crate::sql::binder::validate_unique_output_column_names(
            build.schema.fields.iter().map(|field| &field.name),
        )
    } else {
        crate::sql::binder::validate_unique_output_column_names(&names)
    }
    .map_err(QueryError::from)?;
    rename_output_schema(&mut build.schema, &names)?;
    Ok(stored)
}

fn stored_query(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    sql: &str,
    schema: &Schema,
) -> Result<String, QueryError> {
    use crate::sql::ast::{IdentifierPath, QuerySource, SelectItem};
    use cassie_ddl::lifecycle::relation_reference_text::apply_relation_replacements;
    use cassie_ddl::sql_text_tokens::{chains, tokenize};

    let parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, sql)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let QueryStatement::Select(select) = &parsed.statement else {
        return Err(QueryError::General(
            "materialized view requires a SELECT".into(),
        ));
    };
    let references = crate::sql::binder::select_referenced_relations(select);
    let tokens = tokenize(sql);
    let mut replacements = Vec::new();
    for chain in chains(sql, &tokens) {
        let first = chain.parts[0];
        if first == 0
            || !["from", "join"]
                .iter()
                .any(|word| tokens[first - 1].is_keyword(sql, word))
            || (chain.parts.len() == 1 && names_a_cte(sql, &tokens, first))
        {
            continue;
        }
        let start = tokens[first].start;
        let end = tokens[*chain.parts.last().expect("nonempty identifier chain")].end;
        let Ok(path) = IdentifierPath::parse(&sql[start..end]) else {
            continue;
        };
        if !references.iter().any(|name| name == path.as_str()) {
            continue;
        }
        let resolved = crate::sql::binder::resolve_relation_path(&path, &cassie.catalog, context)
            .map_err(QueryError::Cassie)?;
        if resolved != path.as_str() {
            replacements.push((start, end, resolved));
        }
    }
    // A lone output star over a table has exactly the declared field order.
    // The original output labels can differ from names supplied by a view list.
    let qualifier = match select.projection.as_slice() {
        [SelectItem::Wildcard] => Some(""),
        [SelectItem::Column { name, .. }] if name.ends_with(".*") => name.strip_suffix('*'),
        _ => None,
    };
    if let Some(qualifier) = qualifier.filter(|_| {
        select.set.is_none()
            && select.ctes.is_empty()
            && matches!(
                select.source,
                QuerySource::Collection(_) | QuerySource::Aliased { .. }
            )
    }) {
        if let Some(star) = tokens.iter().find(|token| token.is_punct(sql, b'*')) {
            let expanded = schema
                .fields
                .iter()
                .enumerate()
                .map(|(offset, field)| {
                    let prefix = if offset == 0 { "" } else { qualifier };
                    format!(
                        "{prefix}{}",
                        cassie_catalog::object_identity::quote_identifier(&field.name)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            replacements.push((star.start, star.end, expanded));
        }
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    Ok(apply_relation_replacements(sql, replacements).unwrap_or_else(|| sql.to_owned()))
}

/// Whether a `WITH` may define the name at `position`, which then need not mean
/// the relation of that name. Calls of a function of this name count too.
pub(in crate::executor::execution) fn names_a_cte(
    sql: &str,
    tokens: &[cassie_ddl::sql_text_tokens::Token],
    position: usize,
) -> bool {
    let name = tokens[position].identifier(sql);
    tokens.windows(3).any(|window| {
        window[0].identifier(sql) == name
            && (window[1].is_punct(sql, b'(')
                || (window[1].is_keyword(sql, "as")
                    && (window[2].is_punct(sql, b'(')
                        || window[2].is_keyword(sql, "not")
                        || window[2].is_keyword(sql, "materialized"))))
    })
}

/// The names of all columns of a view with the column list `listed`. A shorter
/// list names the first columns that PostgreSQL shows; the others, and a hidden
/// row identity, keep theirs.
fn leading_column_names(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    query: &str,
    listed: &[String],
    schema: &Schema,
) -> Result<Vec<String>, QueryError> {
    if listed.is_empty() {
        return Ok(Vec::new());
    }
    let parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let hidden = crate::sql::binder::hidden_output_positions(
        &parsed,
        &cassie.catalog,
        context,
        schema.fields.len(),
    )
    .map_err(QueryError::Cassie)?;
    if listed.len() + hidden.len() > schema.fields.len() {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("42601", "too many column names were specified")
                .into(),
        ));
    }
    let mut listed = listed.iter();
    Ok(schema
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            (!hidden.contains(&index))
                .then(|| listed.next().cloned())
                .flatten()
                .unwrap_or_else(|| field.name.clone())
        })
        .collect())
}

fn rename_output_schema(schema: &mut Schema, column_names: &[String]) -> Result<(), QueryError> {
    output_names::apply_column_names(schema, column_names).map_err(QueryError::General)
}

pub(super) fn rename_rebuilt_output(
    schema: &mut Schema,
    stored: &Schema,
) -> Result<(), QueryError> {
    let output_columns = stored
        .fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    rename_output_schema(schema, &output_columns)
}

pub(super) fn capture_source_generations(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    sources: &[String],
) -> Option<BTreeMap<String, ProjectionSourceGeneration>> {
    if sources.is_empty() {
        return None;
    }
    sources
        .iter()
        .map(|source| {
            if crate::executor::execution::entrypoints::changed_in_transaction(
                cassie, session, source,
            ) {
                return None;
            }
            cassie
                .midge
                .statement_projection_source_generation(source)
                .ok()
                .flatten()
                .map(|generation| (source.clone(), generation))
        })
        .collect()
}

pub(super) fn plan_projection_query(
    cassie: &Cassie,
    query: &str,
    stored: Option<&crate::types::Schema>,
    context: &cassie_binder::BindingContext,
) -> Result<ProjectionBuildPlan, QueryError> {
    let mut parsed = crate::sql::parse_statement_in_catalog(&cassie.catalog, context, query)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::sql::definition_guard::statement(&parsed).map_err(QueryError::Cassie)?;
    if crate::sql::parameter_count(&parsed) != 0 {
        return Err(QueryError::General(
            "materialized projection definitions cannot contain bind parameters".into(),
        ));
    }
    if let (Some(stored), QueryStatement::Select(select)) = (stored, &mut parsed.statement) {
        if crate::sql::binder::historical_star(select, stored, &cassie.catalog, context) {
            select.projection.insert(
                0,
                crate::sql::ast::SelectItem::Column {
                    name: "_id".to_owned(),
                    alias: Some("id".to_owned()),
                },
            );
        }
    }
    let bound = crate::sql::binder::bind_with_context(parsed, &cassie.catalog, context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let QueryStatement::Select(select) = &bound.statement.statement else {
        return Err(QueryError::General(
            "materialized projection definition must be a SELECT".into(),
        ));
    };
    let mut schema = crate::sql::binder::relation_schema(select, &cassie.catalog, context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let mut retyped = Vec::new();
    for (output, field) in schema.fields.iter_mut().enumerate() {
        let typmod = field.data_type.atttypmod();
        let stored = crate::sql::binder::stored_type(field.data_type.clone(), typmod);
        if stored != field.data_type {
            let padded_aggregate = matches!(select.projection.get(output),
                Some(crate::sql::ast::SelectItem::Function { function, .. })
                    if function.name.eq_ignore_ascii_case("array_agg"));
            if !padded_aggregate {
                retyped.push(output);
            }
            field.data_type = stored;
        }
    }
    let mut source_collections = crate::sql::binder::select_referenced_relations(select)
        .into_iter()
        .map(|name| crate::sql::binder::resolve_relation_name(&name, &cassie.catalog, context))
        .collect::<Result<Vec<_>, _>>()
        .map_err(QueryError::Cassie)?;
    source_collections.sort();
    source_collections.dedup();
    let mut logical = crate::planner::logical::plan(&bound)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut logical, &cassie.catalog);
    Ok(ProjectionBuildPlan {
        logical,
        select: select.as_ref().clone(),
        schema,
        retyped,
        source_collections,
    })
}

/// `rows` without the trailing blanks of the `char` values in the columns
/// `outputs`, which are stored as `text`.
pub(super) fn without_char_blanks(mut rows: Vec<BatchRow>, outputs: &[usize]) -> Vec<BatchRow> {
    for row in &mut rows {
        for output in outputs {
            match row.entries_mut().get_mut(*output) {
                Some((_, Value::Array(array))) => {
                    array.elements_mut().iter_mut().for_each(drop_blanks);
                }
                Some((_, value)) => drop_blanks(value),
                None => {}
            }
        }
    }
    rows
}

fn drop_blanks(value: &mut Value) {
    if let Value::String(text) = value {
        text.truncate(canonical_char_text(text).len());
    }
}

pub(in crate::executor::execution) fn projection_binding_context(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    projection_name: Option<&str>,
) -> cassie_binder::BindingContext {
    let default_database = cassie.default_database.clone();
    let default_path = vec![crate::catalog::DEFAULT_SCHEMA.to_string()];
    if let Some(session) = session {
        let database = session
            .current_database()
            .unwrap_or(default_database.as_str());
        return if cassie.database_catalog_enforced() {
            cassie_binder::BindingContext::scoped(
                database.to_string(),
                cassie.binding_search_path(session),
            )
        } else {
            cassie_binder::BindingContext::unscoped(
                database.to_string(),
                cassie.binding_search_path(session),
            )
        };
    }

    if let Some(relation) = projection_name.and_then(crate::catalog::RelationId::parse_canonical) {
        let mut path = vec![relation.schema.clone()];
        if !relation
            .schema
            .eq_ignore_ascii_case(crate::catalog::DEFAULT_SCHEMA)
        {
            path.push(crate::catalog::DEFAULT_SCHEMA.to_string());
        }
        return if cassie.database_catalog_enforced() {
            cassie_binder::BindingContext::scoped(relation.database, path)
        } else {
            cassie_binder::BindingContext::unscoped(relation.database, path)
        };
    }

    if cassie.database_catalog_enforced() {
        cassie_binder::BindingContext::scoped(default_database, default_path)
    } else {
        cassie_binder::BindingContext::unscoped(default_database, default_path)
    }
}

/// Refuses to compute the rows of a definition of an earlier version whose
/// column alias lists read other columns now.
pub(in crate::executor::execution) fn refuse_older_definition(
    cassie: &Cassie,
    metadata: &catalog::ProjectionMeta,
) -> Result<(), QueryError> {
    let Some(definition) = &metadata.materialized else {
        return Ok(());
    };
    let context = definition_binding_context(cassie, &metadata.collection, definition);
    crate::sql::binder::check_projection(definition, &cassie.catalog, &context)
        .map_err(QueryError::Cassie)
}

/// The path that a stored definition keeps. A temporary schema belongs to the
/// session, whose tables must not reach the rows of a later refresh.
pub(super) fn definition_search_path(context: &cassie_binder::BindingContext) -> Vec<String> {
    let mut path = context.search_path.clone();
    path.retain(|schema| !crate::catalog::is_temporary_schema(schema));
    if path.is_empty() {
        path.push("pg_catalog".to_owned());
    }
    path
}

/// The context in which the stored query of `collection` resolves names: the one
/// it was created in, so that the session that refreshes it has no influence.
pub(super) fn definition_binding_context(
    cassie: &Cassie,
    collection: &str,
    definition: &crate::catalog::MaterializedProjectionMeta,
) -> cassie_binder::BindingContext {
    let mut context = projection_binding_context(cassie, None, Some(collection));
    if !definition.definition_search_path.is_empty() {
        context
            .search_path
            .clone_from(&definition.definition_search_path);
        context = context.with_definition_relations(&definition.source_collections);
    }
    context
}

/// The functions that the stored query calls, or `None` when its record does
/// not hold the schemas it was created with.
pub(super) fn definition_functions(
    cassie: &Cassie,
    definition: &crate::catalog::MaterializedProjectionMeta,
    context: &cassie_binder::BindingContext,
) -> Option<HashMap<String, FunctionMeta>> {
    (!definition.definition_search_path.is_empty()).then(|| {
        crate::catalog::function_resolution::functions_for_scope(
            &cassie.catalog.list_functions(),
            &context.database,
            &context.search_path,
            context.scopes_database_objects(),
        )
    })
}

pub(super) fn reject_unsupported_sources(
    cassie: &Cassie,
    sources: &[String],
    require_source_collection: bool,
) -> Result<(), QueryError> {
    if require_source_collection && sources.is_empty() {
        return Err(QueryError::General(
            "materialized projection requires at least one source collection".into(),
        ));
    }
    for source in sources {
        if cassie.catalog.is_materialized_projection(source) {
            return Err(QueryError::General(
                "recursive materialized projections are not supported".into(),
            ));
        }
        if virtual_views::schema(source).is_some() {
            return Err(QueryError::General(
                "materialized projections over virtual catalog views are not supported".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn reject_nondeterministic_select(
    select: &crate::sql::ast::SelectStatement,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Result<(), QueryError> {
    for function in functions_in_select(select) {
        let name = function.to_ascii_lowercase();
        if crate::sql::functions::advisory_function_names().any(|advisory| advisory == name)
            || matches!(
                name.as_str(),
                "version"
                    | "nextval"
                    | "currval"
                    | "setval"
                    | "lastval"
                    | "current_schema"
                    | "current_database"
                    | "current_user"
                    | "session_user"
                    | "current_role"
                    | "search"
                    | "search_score"
                    | "hybrid_score"
                    | "snippet"
            )
        {
            return Err(QueryError::General(format!(
                "non-deterministic function '{function}' is not supported in materialized projections"
            )));
        }
        if user_functions
            .get(&name)
            .is_some_and(|function| function.volatility == catalog::Volatility::Volatile)
        {
            return Err(QueryError::General(format!(
                "volatile function '{function}' is not supported in materialized projections"
            )));
        }
    }
    Ok(())
}
