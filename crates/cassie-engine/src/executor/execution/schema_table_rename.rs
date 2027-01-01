//! `ALTER TABLE ... RENAME COLUMN`, `RENAME TO` and `SET SCHEMA`.

use super::super::sequence_default_dependents::same_relation;
use super::{refresh_table_cardinality_stats, schema_foreign_keys, schema_sequence_rename};
use crate::app::{Cassie, CassieSession};
use crate::executor::execution::QueryError;
use cassie_catalog::object_identity::quote_identifier;
use cassie_ddl::lifecycle::relation_reference_text::{
    apply_relation_replacements, possible_table_reference, RelationRewriteNames,
};

use super::super::materialized_projection::query::names_a_cte;
use super::super::view_dependents::{
    definition_context, definition_relations, parsed_select, DefinitionNames,
};

struct Dependents {
    views: Vec<crate::catalog::ViewMeta>,
    projections: Vec<crate::catalog::ProjectionMeta>,
}

impl Dependents {
    fn validate(
        cassie: &Cassie,
        catalog: &crate::catalog::Catalog,
        views: Vec<crate::catalog::ViewMeta>,
        kind: &str,
        moved: Option<(&str, &str)>,
    ) -> Result<Self, QueryError> {
        let mut rewritten = Self {
            views: Vec::new(),
            projections: Vec::new(),
        };
        for view in views {
            if cassie.catalog.is_sql_materialized_view(&view.name) {
                let relations = moved_relations(cassie, &view.name, moved);
                validate_rewritten_definition(cassie, catalog, &view, &relations, kind)?;
                if let Some(moved) = moved {
                    require_same_relations(cassie, catalog, &view, &relations, moved, kind)?;
                }
                let mut projection = cassie
                    .catalog
                    .get_materialized_projection(&view.name)
                    .ok_or_else(|| unsafe_dependent_view_error(&view.name, kind))?;
                let definition = projection
                    .materialized
                    .as_mut()
                    .ok_or_else(|| unsafe_dependent_view_error(&view.name, kind))?;
                definition.query = view.query;
                definition.definition_fingerprint =
                    cassie_maintenance::projections::identity::definition_fingerprint(
                        &definition.query,
                    );
                if let Some((previous, next)) = moved {
                    for source in &mut definition.source_collections {
                        if same_relation(cassie, source, previous) {
                            next.clone_into(source);
                        }
                    }
                    definition.source_collections.sort();
                    projection.source_identity = definition.source_collections.first().cloned();
                }
                definition.state = crate::catalog::MaterializedProjectionState::Stale;
                projection.freshness = crate::catalog::ProjectionFreshness::Stale;
                projection.verification.state =
                    crate::catalog::ProjectionVerificationState::Pending;
                projection.hashes.rows.state = crate::catalog::ProjectionVerificationState::Stale;
                projection.hashes.ranges.state = crate::catalog::ProjectionVerificationState::Stale;
                projection.hashes.root.state = crate::catalog::ProjectionVerificationState::Stale;
                for version in &mut projection.versions {
                    version.source_generations = None;
                }
                rewritten.projections.push(projection);
            } else {
                catalog.unregister_view(&view.name);
                catalog.register_view(view.clone());
                validate_rewritten_view_in_catalog(cassie, catalog, &view, kind)?;
                rewritten.views.push(view);
            }
        }
        Ok(rewritten)
    }

    fn publish(self, cassie: &Cassie) {
        for view in self.views {
            cassie.catalog.register_view(view);
        }
        for projection in self.projections {
            cassie.catalog.register_projection_metadata(projection);
        }
    }
}

pub(super) fn alter_table_rename_column(
    cassie: &Cassie,
    table: &str,
    from: &str,
    to: &str,
) -> Result<(), QueryError> {
    let rewritten_views = prepare_column_view_renames(cassie, table, from, to)?;
    let prepublication = cassie.catalog.detached_transaction_snapshot();
    prepublication.rename_collection_field(table, from, to);
    let dependents =
        Dependents::validate(cassie, &prepublication, rewritten_views, "column", None)?;
    cassie
        .midge
        .alter_collection_rename_column_with_dependents(
            table,
            from,
            to,
            &dependents.views,
            &dependents.projections,
        )
        .map_err(QueryError::from)?;
    cassie.catalog.rename_collection_field(table, from, to);
    schema_sequence_rename::follow_sequence_owners(cassie, |owner| {
        let owned = same_relation(cassie, &owner.table, table)
            && crate::sql::ColumnIdentifierPath::same_stored_field(&owner.column, from);
        if owned {
            to.clone_into(&mut owner.column);
        }
        owned
    })?;
    dependents.publish(cassie);
    schema_foreign_keys::rename_referenced_field(cassie, table, from, to)?;
    crate::executor::execution::property_graph_dependents::rename_column(cassie, table, from, to)?;
    cassie
        .bump_schema_epoch_and_invalidate_query_cache()
        .map_err(QueryError::from)?;
    crate::executor::execution::materialized_projection::mark_source_projections_stale(
        cassie, table,
    )?;
    refresh_table_cardinality_stats(cassie, table)
}

pub(super) fn validate_rewritten_view(
    cassie: &Cassie,
    view: &crate::catalog::ViewMeta,
    kind: &str,
) -> Result<(), QueryError> {
    validate_rewritten_view_in_catalog(cassie, &cassie.catalog, view, kind)
}

pub(super) fn validate_rewritten_view_in_catalog(
    cassie: &Cassie,
    catalog: &crate::catalog::Catalog,
    view: &crate::catalog::ViewMeta,
    kind: &str,
) -> Result<(), QueryError> {
    validate_rewritten_definition(cassie, catalog, view, &[], kind)
}

/// The relations of the stored query of `view` after the rename `moved`.
fn moved_relations(cassie: &Cassie, view: &str, moved: Option<(&str, &str)>) -> Vec<String> {
    let mut relations = definition_relations(cassie, view);
    if let Some((previous, next)) = moved {
        for relation in &mut relations {
            if same_relation(cassie, relation, previous) {
                next.clone_into(relation);
            }
        }
    }
    relations
}

/// Refuses a rename after which the stored query of a materialized view reads
/// other relations, because a reference in its text was not found.
fn require_same_relations(
    cassie: &Cassie,
    catalog: &crate::catalog::Catalog,
    view: &crate::catalog::ViewMeta,
    relations: &[String],
    (previous, next): (&str, &str),
    kind: &str,
) -> Result<(), QueryError> {
    let read = |query: &str, catalog: &crate::catalog::Catalog, relations: &[String]| {
        let mut stored = view.clone();
        query.clone_into(&mut stored.query);
        let context = view_binding_context(cassie, catalog, &stored, relations);
        parsed_select(cassie, &stored).map(|select| {
            crate::sql::binder::select_referenced_relations(&select)
                .into_iter()
                .map(|written| {
                    crate::sql::binder::resolve_relation_name(&written, catalog, &context)
                        .unwrap_or(written)
                })
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let before = cassie
        .catalog
        .get_materialized_projection(&view.name)
        .and_then(|projection| projection.materialized)
        .and_then(|definition| {
            let relations = definition_relations(cassie, &view.name);
            read(&definition.query, &cassie.catalog, &relations)
        })
        .map(|names| {
            names
                .into_iter()
                .map(|name| {
                    if same_relation(cassie, &name, previous) {
                        next.to_owned()
                    } else {
                        name
                    }
                })
                .collect::<std::collections::BTreeSet<_>>()
        });
    if before.is_some() && before == read(&view.query, catalog, relations) {
        Ok(())
    } else {
        Err(unsafe_dependent_view_error(&view.name, kind))
    }
}

fn validate_rewritten_definition(
    cassie: &Cassie,
    catalog: &crate::catalog::Catalog,
    view: &crate::catalog::ViewMeta,
    relations: &[String],
    kind: &str,
) -> Result<(), QueryError> {
    let context = view_binding_context(cassie, catalog, view, relations);
    // `catalog` may hold types under names that the live one does not have yet.
    let parsed = crate::sql::parse_statement_in_catalog(catalog, &context, &view.query)
        .ok()
        .or_else(|| super::super::domain_view_dependents::parse_view(cassie, view, &view.query))
        .ok_or_else(|| unsafe_dependent_view_error(&view.name, kind))?;
    let bound = crate::sql::binder::bind_with_context(parsed, catalog, &context)
        .map_err(|_| unsafe_dependent_view_error(&view.name, kind))?;
    let crate::sql::ast::QueryStatement::Select(select) = &bound.statement.statement else {
        return Err(unsafe_dependent_view_error(&view.name, kind));
    };
    let schema = crate::sql::binder::infer_select_schema_with_context(select, catalog, &context)
        .map_err(|_| unsafe_dependent_view_error(&view.name, kind))?;
    if schema.fields.len() != view.schema.fields.len()
        || schema
            .fields
            .iter()
            .zip(&view.schema.fields)
            .any(|(actual, stored)| actual.data_type != stored.data_type)
    {
        return Err(unsafe_dependent_view_error(&view.name, kind));
    }
    Ok(())
}

fn view_binding_context(
    cassie: &Cassie,
    catalog: &crate::catalog::Catalog,
    view: &crate::catalog::ViewMeta,
    relations: &[String],
) -> cassie_binder::BindingContext {
    if let Some(context) = definition_context(cassie, view, relations) {
        return context;
    }
    let raw_catalog_names =
        super::super::domain_view_dependents::parse_view(cassie, view, &view.query).is_some_and(
            |parsed| {
                let crate::sql::ast::QueryStatement::Select(select) = parsed.statement else {
                    return false;
                };
                crate::sql::binder::select_referenced_relations(&select)
                    .iter()
                    .any(|name| catalog.get_collection(name).is_some())
            },
        );
    let search_schemas = view
        .function_dependency_search_path
        .iter()
        .map(|schema| schema.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    let legacy_function_names = catalog.list_functions().iter().any(|function| {
        matches!(
            crate::catalog::parse_name(&function.name),
            Ok(crate::catalog::ParsedName::SchemaQualified { schema, .. })
                if search_schemas.contains(&schema.to_ascii_lowercase())
        )
    });
    let legacy_graph_names = catalog.list_property_graphs().iter().any(|graph| {
        matches!(
            crate::catalog::parse_name(&graph.name),
            Ok(crate::catalog::ParsedName::SchemaQualified { .. }
                | crate::catalog::ParsedName::Unqualified(_))
        )
    });
    let retained_function_dependencies = catalog
        .list_functions()
        .iter()
        .any(|function| view.function_dependency_ids.contains(&function.object_id));
    if catalog.list_namespaces().is_empty()
        || raw_catalog_names
        || legacy_function_names
        || legacy_graph_names
        || retained_function_dependencies
    {
        let database = if view.function_dependency_database.is_empty() {
            cassie.default_database.clone()
        } else {
            view.function_dependency_database.clone()
        };
        let search_path = if view.function_dependency_search_path.is_empty() {
            vec![crate::catalog::DEFAULT_SCHEMA.to_string()]
        } else {
            view.function_dependency_search_path.clone()
        };
        cassie_binder::BindingContext::unscoped(database, search_path)
    } else if view.function_dependency_database.is_empty() {
        cassie.binding_context_for_session(None)
    } else {
        cassie_binder::BindingContext::scoped(
            view.function_dependency_database.clone(),
            view.function_dependency_search_path.clone(),
        )
    }
}

fn prepare_column_view_renames(
    cassie: &Cassie,
    table: &str,
    from: &str,
    to: &str,
) -> Result<Vec<crate::catalog::ViewMeta>, QueryError> {
    let target = cassie
        .catalog
        .get_collection(table)
        .map(|collection| collection.name)
        .ok_or_else(|| QueryError::General(format!("table '{table}' does not exist")))?;
    let mut dependents =
        crate::executor::execution::view_dependents::views_using_column(cassie, table, from);
    dependents.extend(
        crate::executor::execution::view_dependents::materialized_views_reading(
            cassie,
            table,
            Some(from),
        ),
    );
    let mut rewritten = Vec::with_capacity(dependents.len());
    for mut view in dependents {
        let Some(select) = parsed_select(cassie, &view) else {
            return Err(unsafe_dependent_view_error(&view.name, "column"));
        };
        let mut qualifiers = std::collections::BTreeSet::new();
        let reads = DefinitionTarget {
            cassie,
            names: DefinitionNames::new(cassie, &view),
            target: &target,
        };
        reads.collect_qualifiers(&select.source, &mut qualifiers);
        // A scalar SELECT without a surrounding FROM owns its own qualifier.
        // Do not flatten aliases across sibling or shadowing query scopes.
        if let [crate::sql::ast::SelectItem::Expr { expr, .. }] = select.projection.as_slice() {
            let scalar = expr.subquery_statement().filter(|_| {
                matches!(select.source, crate::sql::ast::QuerySource::SingleRow)
                    && select.ctes.is_empty()
                    && select.set.is_none()
            });
            if let Some(crate::sql::ast::QueryStatement::Select(inner)) =
                scalar.map(|statement| &statement.statement)
            {
                reads.collect_qualifiers(&inner.source, &mut qualifiers);
            }
        }
        if reads.shares_a_qualifier(&qualifiers) {
            return Err(unsafe_dependent_view_error(&view.name, "column"));
        }
        let references = crate::sql::binder::select_referenced_relations(&select);
        let unqualified_safe = references.iter().all(|written| {
            let Some(collection) = reads.collection(written) else {
                if let Some(candidate) = cassie.catalog.get_view(written) {
                    return !candidate
                        .schema
                        .fields
                        .iter()
                        .any(|field| field.name == from);
                }
                return true;
            };
            if collection.name == target {
                return true;
            }
            let fields: Vec<String> = cassie
                .catalog
                .get_view(written)
                .map(|candidate| {
                    candidate
                        .schema
                        .fields
                        .into_iter()
                        .map(|field| field.name)
                        .collect()
                })
                .or_else(|| {
                    cassie
                        .midge
                        .row_schema(&collection.name)
                        .ok()
                        .map(|schema| schema.fields.into_iter().map(|field| field.name).collect())
                })
                .unwrap_or_default();
            !fields.iter().any(|field| field == from)
        });
        let query = if select.projection.len() == 1
            && matches!(
                select.projection.first(),
                Some(crate::sql::ast::SelectItem::Wildcard)
            )
            && references.iter().all(|written| {
                reads
                    .collection(written)
                    .is_none_or(|collection| collection.name == target)
            }) {
            expand_renamed_column_wildcard(&view, from, to)?
        } else {
            rewrite_column_tokens(&view.query, from, to, &qualifiers, unqualified_safe)
                .ok_or_else(|| unsafe_dependent_view_error(&view.name, "column"))?
        };
        if super::super::domain_view_dependents::parse_view(cassie, &view, &query).is_none() {
            return Err(unsafe_dependent_view_error(&view.name, "column"));
        }
        view.query = query;
        rewritten.push(view);
    }
    Ok(rewritten)
}

/// The table whose column is renamed, as the stored query of a view reads it.
struct DefinitionTarget<'a> {
    cassie: &'a Cassie,
    names: DefinitionNames<'a>,
    target: &'a str,
}

impl DefinitionTarget<'_> {
    /// Whether `t.a` may mean the column of the table or of one with its name.
    fn shares_a_qualifier(&self, qualifiers: &std::collections::BTreeSet<String>) -> bool {
        self.names.reads_namesake_of(self.target)
            && qualifiers.contains(&crate::catalog::local_name(self.target).to_ascii_lowercase())
    }

    fn collection(&self, written: &str) -> Option<crate::catalog::CollectionMeta> {
        let name = self.names.relation(written)?;
        self.cassie.catalog.get_collection(&name)
    }

    fn collect_qualifiers(
        &self,
        source: &crate::sql::ast::QuerySource,
        qualifiers: &mut std::collections::BTreeSet<String>,
    ) -> bool {
        use crate::sql::ast::QuerySource;

        match source {
            QuerySource::Collection(path) => {
                let written = path.to_string();
                let found = self
                    .collection(&written)
                    .is_some_and(|collection| collection.name == self.target);
                if found {
                    qualifiers.insert(crate::catalog::local_name(&written).to_ascii_lowercase());
                    qualifiers.insert(written.to_ascii_lowercase());
                }
                found
            }
            QuerySource::Aliased { source, alias, .. } => {
                let mut inner_qualifiers = std::collections::BTreeSet::new();
                let target_found = self.collect_qualifiers(source, &mut inner_qualifiers);
                if target_found {
                    qualifiers.insert(alias.to_ascii_lowercase());
                } else {
                    qualifiers.extend(inner_qualifiers);
                }
                target_found
            }
            QuerySource::Join { left, right, .. } => {
                let left_found = self.collect_qualifiers(left, qualifiers);
                let right_found = self.collect_qualifiers(right, qualifiers);
                left_found || right_found
            }
            QuerySource::TableSample { source, .. } => self.collect_qualifiers(source, qualifiers),
            _ => false,
        }
    }
}

fn expand_renamed_column_wildcard(
    view: &crate::catalog::ViewMeta,
    from: &str,
    to: &str,
) -> Result<String, QueryError> {
    use cassie_ddl::sql_text_tokens::{tokenize, Kind};

    let tokens = tokenize(&view.query);
    let Some(star) = tokens
        .iter()
        .find(|token| token.kind == Kind::Punct && token.is_punct(&view.query, b'*'))
    else {
        return Err(unsafe_dependent_view_error(&view.name, "column"));
    };
    let projection = view
        .schema
        .fields
        .iter()
        .map(|field| {
            if field.name == from {
                quote_identifier(to)
            } else {
                quote_identifier(&field.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut rewritten = String::with_capacity(view.query.len() + projection.len());
    rewritten.push_str(&view.query[..star.start]);
    rewritten.push_str(&projection);
    rewritten.push_str(&view.query[star.end..]);
    Ok(rewritten)
}

fn rewrite_column_tokens(
    sql: &str,
    from: &str,
    to: &str,
    qualifiers: &std::collections::BTreeSet<String>,
    unqualified_safe: bool,
) -> Option<String> {
    use cassie_ddl::sql_text_tokens::{tokenize, Kind};

    let tokens = tokenize(sql);
    let mut replacements = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if !matches!(token.kind, Kind::Word | Kind::Quoted)
            // The token is SQL text and `from` an exact name.
            || !crate::sql::ColumnIdentifierPath::reference_matches_stored(token.text(sql), from)
        {
            continue;
        }
        if tokens
            .get(index.wrapping_sub(1))
            .is_some_and(|previous| previous.is_keyword(sql, "as") || previous.is_punct(sql, b':'))
            || tokens
                .get(index + 1)
                .is_some_and(|next| next.is_punct(sql, b'(') || next.is_punct(sql, b'.'))
        {
            continue;
        }
        let qualified = index >= 2 && tokens[index - 1].is_punct(sql, b'.');
        let belongs_to_target = if qualified {
            tokens[index - 2]
                .identifier(sql)
                .is_some_and(|qualifier| qualifiers.contains(&qualifier.to_ascii_lowercase()))
        } else {
            unqualified_safe
                && !index.checked_sub(1).is_some_and(|previous| {
                    tokens[previous].is_keyword(sql, "from")
                        || tokens[previous].is_keyword(sql, "join")
                })
        };
        if !belongs_to_target {
            continue;
        }
        // `to` is the exact new name; quoting keeps its spelling.
        let replacement = quote_identifier(to);
        replacements.push((token.start, token.end, replacement));
    }
    if replacements.is_empty() {
        return None;
    }
    let mut rewritten = String::with_capacity(sql.len());
    let mut copied = 0;
    for (start, end, replacement) in replacements {
        rewritten.push_str(&sql[copied..start]);
        rewritten.push_str(&replacement);
        copied = end;
    }
    rewritten.push_str(&sql[copied..]);
    Some(rewritten)
}

pub(super) fn alter_table_rename_table(
    cassie: &Cassie,
    table: &str,
    next_table: &str,
) -> Result<(), QueryError> {
    if cassie.catalog.sequence_exists(table) {
        return super::schema_sequence_rename::rename_sequence(cassie, table, next_table);
    }
    let rewritten_views = prepare_table_view_renames(cassie, table, next_table)?;
    cassie.catalog.reject_relation_move_target(next_table)?;
    if cassie.catalog.exists(next_table) {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new(
                "42P07",
                format!(
                    "relation \"{}\" already exists",
                    crate::catalog::local_name(next_table)
                ),
            )
            .into(),
        ));
    }
    let prepublication = cassie.catalog.detached_transaction_snapshot();
    prepublication
        .rename_collection(table, next_table)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let dependents = Dependents::validate(
        cassie,
        &prepublication,
        rewritten_views,
        "table",
        Some((table, next_table)),
    )?;
    cassie
        .midge
        .rename_collection_with_dependents(
            table,
            next_table,
            &dependents.views,
            &dependents.projections,
        )
        .map_err(QueryError::from)?;
    cassie
        .catalog
        .rename_collection(table, next_table)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.refresh_projection_metadata(next_table)?;
    dependents.publish(cassie);
    // PostgreSQL retains the local name of a SERIAL sequence across a table
    // rename. Only the owner reference moves with the table.
    schema_sequence_rename::follow_sequence_owners(cassie, |owner| {
        let owned = same_relation(cassie, &owner.table, table);
        if owned {
            owner.table = cassie.midge.canonical_collection_name(next_table);
        }
        owned
    })?;
    crate::executor::execution::property_graph_dependents::rename_table(cassie, table, next_table)?;
    schema_foreign_keys::rename_referenced_table(cassie, table, next_table)?;
    cassie
        .bump_schema_epoch_and_invalidate_query_cache()
        .map_err(QueryError::from)
}

/// `ALTER VIEW ... RENAME TO`: the view keeps its identity, and the views that
/// read it follow.
pub(super) fn rename_view(cassie: &Cassie, view: &str, next_view: &str) -> Result<(), QueryError> {
    let mut renamed = cassie
        .catalog
        .get_view(view)
        .ok_or_else(|| cassie_runtime::CassieError::CollectionNotFound(view.to_owned()))?;
    let previous = renamed.name.clone();
    cassie.catalog.reject_relation_move_target(next_view)?;
    if cassie.catalog.relation_exists(next_view) {
        return Err(cassie_runtime::CassieError::CatalogObjectAlreadyExists {
            kind: cassie_runtime::CatalogObjectKind::Relation,
            name: next_view.to_owned(),
        }
        .into());
    }
    let rewritten = prepare_table_view_renames(cassie, &previous, next_view)?;
    next_view.clone_into(&mut renamed.name);
    let prepublication = cassie.catalog.detached_transaction_snapshot();
    prepublication.unregister_view(&previous);
    prepublication.register_view(renamed.clone());
    let dependents = Dependents::validate(
        cassie,
        &prepublication,
        rewritten,
        "view",
        Some((&previous, next_view)),
    )?;
    cassie
        .midge
        .delete_view(&previous)
        .map_err(QueryError::from)?;
    for view in std::iter::once(&renamed).chain(&dependents.views) {
        cassie.midge.put_view(view).map_err(QueryError::from)?;
    }
    for projection in &dependents.projections {
        cassie
            .midge
            .put_projection_metadata(projection)
            .map_err(QueryError::from)?;
    }
    cassie.catalog.unregister_view(&previous);
    cassie.catalog.register_view(renamed);
    dependents.publish(cassie);
    cassie
        .bump_schema_epoch_and_invalidate_query_cache()
        .map_err(QueryError::from)
}

fn prepare_table_view_renames(
    cassie: &Cassie,
    table: &str,
    next_table: &str,
) -> Result<Vec<crate::catalog::ViewMeta>, QueryError> {
    let target = cassie
        .catalog
        .get_collection(table)
        .map(|collection| collection.name)
        .or_else(|| cassie.catalog.get_view(table).map(|view| view.name))
        .ok_or_else(|| QueryError::General(format!("table '{table}' does not exist")))?;
    let mut rewritten = Vec::new();
    let mut views = cassie.catalog.list_views();
    views.extend(
        crate::executor::execution::view_dependents::materialized_views_reading(
            cassie, table, None,
        ),
    );
    for mut view in views {
        let Some(select) = parsed_select(cassie, &view) else {
            if possible_table_reference(&view.query, &crate::catalog::local_name(&target)) {
                return Err(unsafe_dependent_view_error(&view.name, "table"));
            }
            continue;
        };
        let relation_references = crate::sql::binder::select_referenced_relations(&select);
        let relations = definition_relations(cassie, &view.name);
        let context = view_binding_context(cassie, &cassie.catalog, &view, &relations);
        let resolved_target =
            crate::sql::binder::resolve_relation_name(&target, &cassie.catalog, &context)
                .unwrap_or_else(|_| target.clone());
        let references_target = relation_references.iter().any(|written| {
            written == &target
                || crate::sql::binder::resolve_relation_name(written, &cassie.catalog, &context)
                    .is_ok_and(|resolved| resolved == resolved_target)
        });
        if !references_target {
            continue;
        }
        let Some(query) = rewrite_relation_references(
            &view.query,
            &relation_references,
            &resolved_target,
            next_table,
            cassie,
            &context,
        ) else {
            return Err(unsafe_dependent_view_error(&view.name, "table"));
        };
        if crate::executor::execution::domain_view_dependents::parse_view(cassie, &view, &query)
            .is_none()
        {
            return Err(unsafe_dependent_view_error(&view.name, "table"));
        }
        view.query = query;
        rewritten.push(view);
    }
    Ok(rewritten)
}

fn rewrite_relation_references(
    sql: &str,
    references: &[String],
    target: &str,
    next_relation: &str,
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
) -> Option<String> {
    use cassie_ddl::sql_text_tokens::{chains, tokenize};

    let names = RelationRewriteNames::new(target, next_relation);
    let target_references =
        relation_reference_tokens(references, target, &names.target_local, cassie, context);
    let tokens = tokenize(sql);
    let mut replacements = Vec::new();
    for chain in chains(sql, &tokens) {
        for relation in &target_references {
            if chain.parts.len() < relation.len()
                || !chain.parts.iter().take(relation.len()).zip(relation).all(
                    |(index, expected)| {
                        tokens[*index]
                            .identifier(sql)
                            .is_some_and(|found| found == *expected)
                    },
                )
            {
                continue;
            }
            let relation_end = chain.parts[relation.len() - 1];
            let is_qualified_column = chain.parts.len() > relation.len()
                && tokens[chain.parts[relation.len() - 1] + 1].is_punct(sql, b'.')
                && !tokens
                    .get(chain.parts[relation.len()] + 1)
                    .is_some_and(|token| token.is_punct(sql, b'('));
            let is_source = chain
                .parts
                .first()
                .and_then(|first| first.checked_sub(1))
                .is_some_and(|previous| {
                    tokens[previous].is_keyword(sql, "from")
                        || tokens[previous].is_keyword(sql, "join")
                });
            if !is_qualified_column && !is_source {
                continue;
            }
            // The name may mean a common table expression in one place and the
            // relation in another.
            if relation.len() == 1 && names_a_cte(sql, &tokens, relation_end) {
                return None;
            }
            let token = tokens[relation_end];
            let replacement = if relation.len() == 1 && names.schema_changed {
                let next_schema = names
                    .next_schema
                    .as_deref()
                    .expect("schema change identity");
                let schema = if chain
                    .parts
                    .first()
                    .is_some_and(|&index| tokens[index].text(sql).starts_with('"'))
                {
                    quote_identifier(next_schema)
                } else {
                    next_schema.to_owned()
                };
                let local = if token.text(sql).starts_with('"') {
                    quote_identifier(&names.next_local)
                } else {
                    names.next_local.clone()
                };
                format!("{schema}.{local}")
            } else if token.text(sql).starts_with('"') {
                quote_identifier(&names.next_local)
            } else {
                names.next_local.clone()
            };
            replacements.push((token.start, token.end, replacement));
            if relation.len() >= 2 && names.schema_changed {
                let next_schema = names
                    .next_schema
                    .as_deref()
                    .expect("schema change identity");
                let schema_index = relation.len() - 2;
                let schema_token = tokens[chain.parts[schema_index]];
                let schema_replacement = if schema_token.text(sql).starts_with('"') {
                    quote_identifier(next_schema)
                } else {
                    next_schema.to_owned()
                };
                replacements.push((schema_token.start, schema_token.end, schema_replacement));
            }
            break;
        }
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    replacements.dedup_by_key(|(start, _, _)| *start);
    apply_relation_replacements(sql, replacements)
}

fn relation_reference_tokens(
    references: &[String],
    target: &str,
    target_local: &str,
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
) -> Vec<Vec<String>> {
    use cassie_ddl::sql_text_tokens::tokenize;

    let mut found = references
        .iter()
        .filter(|written| {
            *written == target
                || crate::sql::binder::resolve_relation_name(written, &cassie.catalog, context)
                    .is_ok_and(|resolved| resolved == target)
        })
        .map(|written| {
            tokenize(written)
                .iter()
                .filter_map(|token| token.identifier(written))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    if !found.iter().any(|reference| reference.len() == 1) {
        found.push(vec![target_local.to_string()]);
    }
    found
}

fn unsafe_dependent_view_error(view: &str, kind: &str) -> QueryError {
    QueryError::Cassie(
        cassie_runtime::DiagnosticError::new(
            "2BP01",
            format!("cannot rename {kind} because a dependent view cannot be safely rewritten"),
        )
        .with_detail(format!("dependent object: view {view}"))
        .into(),
    )
}

pub(super) fn alter_table_set_schema(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    target_schema: &str,
) -> Result<(), QueryError> {
    let relation = crate::catalog::RelationId::parse_canonical(table).unwrap_or_else(|| {
        let path =
            crate::sql::ast::IdentifierPath::parse(table).expect("binder admitted relation path");
        match path.parsed_name().expect("binder admitted relation name") {
            crate::catalog::ParsedName::Unqualified(name) => crate::catalog::RelationId::new(
                cassie.default_database.clone(),
                crate::catalog::DEFAULT_SCHEMA.to_string(),
                name,
            ),
            crate::catalog::ParsedName::SchemaQualified { schema, name } => {
                crate::catalog::RelationId::new(cassie.default_database.clone(), schema, name)
            }
            crate::catalog::ParsedName::DatabaseQualified {
                database,
                schema,
                name,
            } => crate::catalog::RelationId::new(database, schema, name),
        }
    });
    let schema = crate::catalog::SchemaId::parse_canonical(target_schema).unwrap_or_else(|| {
        crate::catalog::SchemaId::new(cassie.default_database.clone(), target_schema)
    });
    let next_table =
        crate::catalog::RelationId::new(relation.database.clone(), schema.schema, relation.name)
            .canonical_name();
    if table == next_table {
        return Ok(());
    }
    cassie.catalog.reject_relation_move_target(&next_table)?;
    if cassie.catalog.exists(&next_table) {
        return Err(QueryError::General(format!(
            "collection '{next_table}' already exists"
        )));
    }
    let sequence_move =
        schema_sequence_rename::prepare_owned_table_sequence_move(cassie, table, &next_table)?;
    let rewritten_views = prepare_table_view_renames(cassie, table, &next_table)?;
    let prepublication = cassie.catalog.detached_transaction_snapshot();
    prepublication
        .rename_collection(table, &next_table)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let dependents = Dependents::validate(
        cassie,
        &prepublication,
        rewritten_views,
        "schema",
        Some((table, &next_table)),
    )?;

    cassie
        .midge
        .rename_collection_with_dependents(
            table,
            &next_table,
            &dependents.views,
            &dependents.projections,
        )
        .map_err(QueryError::from)?;
    cassie
        .catalog
        .rename_collection(table, &next_table)
        .map_err(QueryError::from)?;
    cassie.refresh_projection_metadata(&next_table)?;
    dependents.publish(cassie);
    if let Some(session) = session {
        session
            .rename_transaction_collections(&[(table.to_owned(), next_table.clone())])
            .map_err(QueryError::from)?;
    }
    schema_sequence_rename::move_owned_table_sequences(cassie, sequence_move)?;
    crate::executor::execution::property_graph_dependents::rename_table(
        cassie,
        table,
        &next_table,
    )?;
    schema_foreign_keys::rename_referenced_table(cassie, table, &next_table)?;
    cassie
        .bump_schema_epoch_and_invalidate_query_cache()
        .map_err(QueryError::from)?;
    crate::executor::execution::materialized_projection::mark_source_projections_stale(
        cassie, table,
    )?;
    Ok(())
}
