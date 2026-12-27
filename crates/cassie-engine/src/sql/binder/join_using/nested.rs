//! Rewrite only unqualified merged keys that a nearer SELECT does not own.

use super::{
    inference, lower_clauses, rewrite, ColumnIdentifierPath, QuerySource, SelectStatement,
    UsingScope, VisibleColumn,
};
use crate::sql::ast::{ParsedStatement, QueryStatement};
use cassie_runtime::CassieError;
use std::collections::HashSet;

pub(super) fn statement(
    statement: &mut ParsedStatement,
    outer: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
) -> Result<(), CassieError> {
    if let QueryStatement::Select(select) = &mut statement.statement {
        query(select, outer, scope)?;
    }
    Ok(())
}

fn query(
    select: &mut SelectStatement,
    outer: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
) -> Result<(), CassieError> {
    if !outer.iter().any(|column| column.merged) {
        return Ok(());
    }
    let Ok(local_fields) = local_fields(select, scope) else {
        // Leave unresolved sources to ordinary binding. The containing
        // scope may not establish a merged reference over an unknown local one.
        return Ok(());
    };
    let visible = outer
        .iter()
        .filter(|column| column.join_name.is_some() || !local_fields.contains(&column.name))
        .cloned()
        .collect::<Vec<_>>();
    lower_clauses(select, &visible, scope, false)?;
    // SET branches own their separate input namespaces.
    if let Some(set) = &mut select.set {
        query(&mut set.right, outer, scope)?;
    }
    Ok(())
}

fn local_fields(
    select: &SelectStatement,
    scope: &UsingScope<'_, '_>,
) -> Result<HashSet<String>, CassieError> {
    let mut ctes = scope.ctes.clone();
    for cte in &select.ctes {
        let schema = inference::infer_cte_schema_with_parameters(
            cte,
            scope.catalog,
            &ctes,
            &scope.functions,
            scope.scope.declared_oids,
        )?;
        ctes.insert(cte.name.clone(), schema);
    }
    let schema = match &select.source {
        QuerySource::Collection(name) if ctes.contains_key(name.as_str()) => {
            ctes.remove(name.as_str()).expect("known local CTE")
        }
        source => inference::infer_source_output(
            source,
            scope.catalog,
            &ctes,
            &scope.functions,
            scope.scope.declared_oids,
            None,
        )?,
    };
    Ok(schema
        .fields
        .into_iter()
        .map(|field| ColumnIdentifierPath::stored_field_key(&field.name))
        .collect())
}

pub(super) fn lateral(
    source: &mut QuerySource,
    columns: &[VisibleColumn],
    scope: &UsingScope<'_, '_>,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            lateral(source, columns, scope)
        }
        QuerySource::Subquery {
            select,
            lateral: true,
            ..
        } => query(select, columns, scope),
        QuerySource::TableFunction {
            function,
            lateral: true,
            ..
        } => function
            .expressions_mut()
            .try_for_each(|expr| rewrite(expr, columns, scope)),
        _ => Ok(()),
    }
}
