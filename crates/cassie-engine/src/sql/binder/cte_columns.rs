//! Bind CTE declarations and expose their ordered row shape.

use super::super::bind_recursive_cte_query;
use super::{BindingContext, Catalog, CteQuery, CteScope, HashMap, HashSet, QuerySource};
use crate::sql::ast::CommonTableExpression;
use cassie_runtime::CassieError;

pub(in super::super) fn bind_declarations(
    ctes: Vec<CommonTableExpression>,
    recursive_with: bool,
    catalog: &Catalog,
    scope: &mut CteScope<'_>,
    lateral_fields: &HashSet<String>,
    context: &BindingContext,
) -> Result<Vec<CommonTableExpression>, CassieError> {
    let mut local_names = HashSet::new();
    let mut bound_ctes = Vec::with_capacity(ctes.len());
    for cte in ctes {
        let cte_name = cte.name.as_str();
        let cte_key = register_cte_name(cte_name, &mut local_names)?;

        let declared_aliases = cte.aliases.clone();
        let starred = has_star_body(&cte.query);
        if starred
            && !declared_aliases.is_empty()
            && !context.older_definitions.is_empty()
            && passes_identity(&cte.query, catalog, scope).unwrap_or(false)
        {
            super::super::stored_definitions::refuse_hidden_list(context)?;
        }
        let mut query = match cte.query {
            CteQuery::Simple(next) => {
                reject_recursive_self_reference(recursive_with, cte_name, next.as_ref())?;
                CteQuery::Simple(Box::new(super::super::cte_bodies::bind_simple_body(
                    *next,
                    catalog,
                    scope,
                    lateral_fields,
                    context,
                )?))
            }
            CteQuery::Recursive {
                operator,
                base,
                recursive,
            } => bind_recursive_cte_query(
                CteQuery::Recursive {
                    operator,
                    base,
                    recursive,
                },
                &declared_aliases,
                catalog,
                scope,
                cte_name,
                &super::super::recursive::RecursiveCteClauses {
                    enclosing: lateral_fields,
                    search: cte.search.as_ref(),
                    cycle: cte.cycle.as_ref(),
                },
                context,
            )?,
        };

        super::super::output_names::name_with_query_columns(&mut query);

        let (_, mut stored_aliases) = cte_column_aliases(
            &cte.name,
            &declared_aliases,
            (&query, starred),
            &bound_ctes,
            catalog,
            (scope, context),
        )?;
        let listed = !declared_aliases.is_empty() && !declared_aliases.iter().any(|a| a == "*");
        if listed && starred && cte.search.is_none() && cte.cycle.is_none() {
            super::super::column_list::drop_hidden_columns(
                &mut query,
                &mut stored_aliases,
                catalog,
                scope,
            );
        }
        let bound_cte = crate::sql::ast::CommonTableExpression {
            name: cte.name,
            aliases: stored_aliases,
            query,
            materialization: cte.materialization,
            search: cte.search,
            cycle: cte.cycle,
            inherited: cte.inherited,
        };
        let declaration = binding(&bound_cte, scope, catalog, context)?;
        scope.insert(cte_key, declaration);
        bound_ctes.push(bound_cte);
    }
    Ok(bound_ctes)
}

/// Whether the body as written has a `*` in its list.
fn has_star_body(query: &CteQuery) -> bool {
    let statement = match query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    super::super::cte_bodies::select_view(statement)
        .is_some_and(|select| super::super::column_list::has_star(&select.projection))
}

fn register_cte_name(name: &str, local_names: &mut HashSet<String>) -> Result<String, CassieError> {
    if name.is_empty() {
        return Err(CassieError::Planner("CTE name cannot be empty".into()));
    }
    let normalized = name.to_owned();
    if !local_names.insert(normalized.clone()) {
        return Err(cassie_runtime::DiagnosticError::new(
            "42712",
            format!("WITH query name \"{name}\" specified more than once"),
        )
        .into());
    }
    Ok(normalized)
}

fn reject_recursive_self_reference(
    recursive: bool,
    cte_name: &str,
    query: &crate::sql::ast::ParsedStatement,
) -> Result<(), CassieError> {
    if recursive && super::super::recursive_cte_references_self(query, cte_name) {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P19",
            format!(
                "recursive query \"{cte_name}\" does not have the form non-recursive-term UNION [ALL] recursive-term"
            ),
        )
        .into());
    }
    Ok(())
}

/// Delimited CTE names need the same component-preserving row qualifier as an
/// explicit same-name alias. Keep producer identity on the inner Cte source.
pub(super) fn preserve_implicit_qualifiers(
    source: &mut QuerySource,
    scope: &super::super::CteScope<'_>,
) {
    let name = match source {
        QuerySource::Join { left, right, .. } => {
            preserve_implicit_qualifiers(left, scope);
            preserve_implicit_qualifiers(right, scope);
            return;
        }
        QuerySource::Collection(path) => crate::sql::cte_identity::reference_name(path),
        QuerySource::Cte(name) => Some(name.as_str()),
        // Explicit aliases own their namespace. Subqueries bind their own scope.
        _ => None,
    };
    let Some(name) = name.filter(|name| scope.contains_key(*name)) else {
        return;
    };
    let alias = crate::sql::cte_identity::qualifier(name);
    if alias != name {
        *source = QuerySource::Aliased {
            source: Box::new(QuerySource::Cte(name.to_owned())),
            alias,
            column_aliases: Vec::new(),
        };
    }
}

pub(super) fn binding(
    cte: &crate::sql::ast::CommonTableExpression,
    scope: &super::super::CteScope<'_>,
    catalog: &Catalog,
    context: &super::super::BindingContext,
) -> Result<super::super::CteBinding, CassieError> {
    let functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let row_scope = scope
        .iter()
        .map(|(name, binding)| (name.clone(), binding.row_fields.clone()))
        .collect();
    let source_fields = super::super::wildcard::cte_source_fields_with_parameters(
        cte,
        &row_scope,
        catalog,
        &functions,
        scope.declared_oids,
    )?;
    let row_fields = source_fields
        .iter()
        .map(|field| crate::types::FieldSchema {
            name: if field.hidden {
                super::super::inference::HIDDEN_SOURCE_IDENTITY.to_owned()
            } else {
                field.visible.clone()
            },
            data_type: field.data_type.clone(),
            nullable: field.nullable,
        })
        .collect::<Vec<_>>();
    let visible = row_fields
        .iter()
        .enumerate()
        .filter(|&(index, _field)| !source_fields[index].hidden)
        .map(|(_index, field)| field.name.clone())
        .collect::<Vec<_>>();
    let identities = source_fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| field.hidden.then_some(index))
        .collect();
    Ok(super::super::CteBinding {
        visible,
        row_fields,
        identities,
    })
}

/// The names a derived table exposes. A `*` in its list stands for the columns
/// of its source, so that a name which none of them has can belong to an
/// enclosing query. It stays `*`, which admits every name, when they cannot be
/// told here.
pub(super) fn derived_fields(
    alias: &str,
    select: &super::SelectStatement,
    catalog: &Catalog,
    scope: &super::CteScope<'_>,
) -> super::HashSet<String> {
    let mut names = Vec::new();
    for item in &select.projection {
        let columns = matches!(item, super::SelectItem::Wildcard)
            .then(|| super::super::wildcard::star_fields(select, scope, catalog))
            .flatten();
        let Some(columns) = columns else {
            names.extend(super::projected_column_names(std::slice::from_ref(item)));
            continue;
        };
        for column in columns {
            names.push(column.name);
        }
    }
    super::qualified_fields(alias, names)
}

/// Validation exposes the existing legacy identity alias until logical rewriting.
pub(super) fn source_fields(
    name: &str,
    binding: &super::super::CteBinding,
) -> super::HashSet<String> {
    super::qualified_fields(
        &crate::sql::cte_identity::qualifier(name),
        binding.visible.clone(),
    )
}

/// Returns a CTE's visible column names and the alias list stored on the
/// bound CTE. Without a declared list both are the body's output names (`*`
/// for a wildcard body). A declared list may be shorter than the body's
/// output, as in PostgreSQL: it renames the leading columns and the rest keep
/// their names. A longer list, or any mismatch for a recursive CTE, is an
/// error. The hidden row identity that a `*` of the body passes on takes no
/// name of the list.
pub(super) fn cte_column_aliases(
    cte_name: &str,
    declared: &[String],
    (query, starred): (&CteQuery, bool),
    bound_ctes: &[crate::sql::ast::CommonTableExpression],
    catalog: &Catalog,
    (scope, context): (&CteScope<'_>, &super::super::BindingContext),
) -> Result<(Vec<String>, Vec<String>), CassieError> {
    let visible = super::cte_output_fields(query)?;
    if declared.is_empty() {
        return Ok((visible.clone(), visible));
    }
    let recursive = matches!(query, CteQuery::Recursive { .. });
    let visible = if visible.len() == 1 && visible[0] == "*" {
        wildcard_cte_columns(cte_name, query, bound_ctes, catalog).unwrap_or(visible)
    } else {
        visible
    };
    if visible.len() == 1 && visible[0] == "*" {
        return Ok((declared.to_vec(), declared.to_vec()));
    }
    let hidden = hidden_columns(query, starred, visible.len(), scope, catalog);
    if !hidden.is_empty() {
        super::super::stored_definitions::refuse_hidden_list(context)?;
    }
    if super::super::column_list::is_spread(declared, visible.len(), &hidden) {
        return Ok((declared.to_vec(), declared.to_vec()));
    }
    let named = visible.len().saturating_sub(hidden.len());
    if declared.len() > named || (recursive && declared.len() != named) {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P10",
            format!("CTE '{cte_name}' alias count does not match output columns"),
        )
        .into());
    }
    let stored = super::super::column_list::spread(&visible, &hidden, declared);
    Ok((stored.clone(), stored))
}

/// Inspect physical provenance for the older-definition guard. The visible
/// CTE columns no longer include the identity that older lists named.
fn passes_identity(
    query: &CteQuery,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<bool, CassieError> {
    let statement = match query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    let Some(select) = super::super::cte_bodies::select_view(statement) else {
        return Ok(false);
    };
    let fields = super::super::inference::infer_select_source_fields(
        &select,
        catalog,
        &super::super::aliases::source_schemas(scope),
        &HashMap::new(),
        scope.declared_oids,
        None,
    )?;
    Ok(fields.iter().any(|field| field.hidden))
}

/// The positions of the hidden row identities among the `width` columns of the
/// body of `query`.
fn hidden_columns(
    query: &CteQuery,
    starred: bool,
    width: usize,
    scope: &CteScope<'_>,
    catalog: &Catalog,
) -> Vec<usize> {
    let statement = match query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    super::super::cte_bodies::select_view(statement)
        .filter(|_| starred)
        .map_or_default(|select| {
            super::super::identity_origin::select_positions(&select, width, scope, catalog)
        })
}

/// The output column names of a wildcard CTE body, in row order.
fn wildcard_cte_columns(
    cte_name: &str,
    query: &CteQuery,
    bound_ctes: &[crate::sql::ast::CommonTableExpression],
    catalog: &Catalog,
) -> Option<Vec<String>> {
    let mut in_scope = bound_ctes.to_vec();
    in_scope.push(crate::sql::ast::CommonTableExpression {
        name: cte_name.to_string(),
        aliases: Vec::new(),
        query: query.clone(),
        materialization: crate::sql::ast::CteMaterialization::Default,
        search: None,
        cycle: None,
        inherited: false,
    });
    let schema = super::super::source_schema::derived_source_schema(
        &QuerySource::Cte(cte_name.to_string()),
        &in_scope,
        catalog,
        &HashMap::new(),
    )?;
    Some(schema.fields.into_iter().map(|field| field.name).collect())
}
