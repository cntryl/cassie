use super::cte_bodies::bind_simple_body;
use super::select::{cte_output_fields, validate_recursive_cte_shape};
use super::{
    recursive_cte_reference_count, recursive_cte_references_self, Catalog, CteQuery, CteScope,
};
use crate::sql::ast::{CteCycle, CteSearch};
use cassie_runtime::CassieError;

pub(super) struct RecursiveCteClauses<'a> {
    /// Columns of the rows around the statement, which both terms may refer to.
    pub(super) enclosing: &'a super::HashSet<String>,
    pub(super) search: Option<&'a CteSearch>,
    pub(super) cycle: Option<&'a CteCycle>,
}

pub(super) fn bind_recursive_cte_query(
    query: CteQuery,
    declared_aliases: &[String],
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    cte_name: &str,
    clauses: &RecursiveCteClauses<'_>,
    context: &cassie_binder::BindingContext,
) -> Result<CteQuery, CassieError> {
    let CteQuery::Recursive {
        operator,
        base,
        recursive,
    } = query
    else {
        return Err(CassieError::Planner(
            "recursive CTE binding received a non-recursive query".into(),
        ));
    };
    let cte_key = cte_name.to_owned();
    if recursive_cte_references_self(base.as_ref(), cte_name) {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' anchor cannot reference itself"
        )));
    }

    let recursive_aliases = if declared_aliases.is_empty() {
        cte_output_fields(&CteQuery::Simple(base.clone()))?
    } else {
        declared_aliases.to_vec()
    };
    if recursive_aliases.is_empty() || recursive_aliases.iter().any(|alias| alias == "*") {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' requires named output columns"
        )));
    }
    let bound_base = bind_simple_body(*base, catalog, outer_scope, clauses.enclosing, context)?;
    let mut row_fields = anchor_fields(
        &bound_base,
        outer_scope,
        catalog,
        context,
        &recursive_aliases,
    )?;
    let functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    super::wildcard::append_search_cycle_fields(
        cte_name,
        &mut row_fields,
        clauses.search,
        clauses.cycle,
        &functions,
    )?;
    let visible = row_fields.iter().map(|field| field.name.clone()).collect();
    let mut recursive_scope = outer_scope.clone();
    recursive_scope.insert(
        cte_key,
        super::CteBinding {
            visible,
            row_fields,
            identities: Vec::new(),
        },
    );

    let mut recursive = recursive;
    if clauses.search.is_some() || clauses.cycle.is_some() {
        list_own_columns(&mut recursive, cte_name, &recursive_aliases);
    }
    // Reject repeated self-references before their identical names reach
    // the ordinary FROM namespace checks.
    reject_multiple_references(&recursive, cte_name)?;
    let bound_recursive = bind_simple_body(
        *recursive,
        catalog,
        &recursive_scope,
        clauses.enclosing,
        context,
    )?;

    reject_multiple_references(&bound_recursive, cte_name)?;
    if !recursive_cte_references_self(&bound_recursive, cte_name) {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' must reference itself in recursive term"
        )));
    }
    validate_recursive_cte_shape(
        &bound_base,
        &bound_recursive,
        catalog,
        outer_scope,
        cte_name,
        &recursive_aliases,
        context,
    )?;

    Ok(CteQuery::Recursive {
        operator,
        base: Box::new(bound_base),
        recursive: Box::new(bound_recursive),
    })
}

fn reject_multiple_references(
    term: &crate::sql::ast::ParsedStatement,
    cte_name: &str,
) -> Result<(), CassieError> {
    if recursive_cte_reference_count(term, cte_name) > 1 {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' has unsupported multiple recursive references"
        )));
    }
    Ok(())
}

/// Writes a `*` over the recursive query itself as its declared columns. The
/// columns of `SEARCH` and `CYCLE` are not among them.
fn list_own_columns(
    body: &mut crate::sql::ast::ParsedStatement,
    cte_name: &str,
    columns: &[String],
) {
    let super::QueryStatement::Select(select) = &mut body.statement else {
        return;
    };
    let (source, qualifier) = match &select.source {
        super::QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } if column_aliases.is_empty() => (source.as_ref(), alias.clone()),
        source => (source, crate::sql::cte_identity::qualifier(cte_name)),
    };
    let reads_itself = matches!(source, super::QuerySource::Collection(path)
        if crate::sql::cte_identity::reference_name(path) == Some(cte_name));
    if !reads_itself {
        return;
    }
    let star = format!("{qualifier}.*");
    let listed = std::mem::take(&mut select.projection);
    for item in listed {
        let is_star = match &item {
            super::SelectItem::Wildcard => true,
            super::SelectItem::Column { name, .. } => *name == star,
            _ => false,
        };
        if is_star {
            let own = columns.iter().map(|name| super::SelectItem::Column {
                name: name.clone(),
                alias: None,
            });
            select.projection.extend(own);
        } else {
            select.projection.push(item);
        }
    }
}

fn anchor_fields(
    base: &crate::sql::ast::ParsedStatement,
    outer_scope: &CteScope<'_>,
    catalog: &Catalog,
    context: &cassie_binder::BindingContext,
    aliases: &[String],
) -> Result<Vec<crate::types::FieldSchema>, CassieError> {
    let super::QueryStatement::Select(select) = &base.statement else {
        return Err(CassieError::Planner(
            "recursive CTE anchor must be a SELECT statement".into(),
        ));
    };
    let schemas = outer_scope
        .iter()
        .map(|(name, binding)| {
            (
                name.clone(),
                crate::types::Schema {
                    fields: binding.row_fields.clone(),
                },
            )
        })
        .collect();
    let functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let mut schema =
        super::inference::infer_select_schema_with_scope(select, catalog, &schemas, &functions)?;
    if schema.fields.len() != aliases.len() {
        return Err(CassieError::Planner(
            "recursive CTE anchor column count mismatch".into(),
        ));
    }
    for (field, alias) in schema.fields.iter_mut().zip(aliases) {
        field.name.clone_from(alias);
    }
    Ok(schema.fields)
}
