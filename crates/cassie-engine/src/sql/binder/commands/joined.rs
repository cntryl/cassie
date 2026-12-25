//! `UPDATE ... FROM`, `DELETE ... USING`, tuple-subquery assignments and
//! `RETURNING` row images bind against the target joined to its source.

use super::super::boolean_bindings::row_image_fields;
use super::super::outer_refs::untyped_nulls;
use super::super::{coalesce_results::ResultTypes, BindingContext, Catalog, HashSet};
use super::mutations::{
    bind_assignments, bind_mutation_source, bind_predicate, bind_returning, resolve_target,
    target_qualifier, JoinedScope, StarOrder,
};
use super::write_names::{self, Write};
use crate::sql::ast::{DeleteStatement, IdentifierPath, QuerySource, UpdateStatement};
use cassie_runtime::CassieError;

fn target_only_scope(
    table: &str,
    qualifier: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<JoinedScope, CassieError> {
    let source = QuerySource::Aliased {
        source: Box::new(QuerySource::Collection(
            IdentifierPath::parse(table).map_err(CassieError::Planner)?,
        )),
        alias: qualifier.to_string(),
        column_aliases: Vec::new(),
    };
    Ok(JoinedScope {
        types: ResultTypes::for_source(&source, &[], catalog, context)?,
        ambiguous: HashSet::new(),
        sources: Vec::new(),
        ctes: Vec::new(),
    })
}

pub(super) fn bind_joined_update(
    mut statement: UpdateStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<UpdateStatement, CassieError> {
    let (table, schema) = resolve_target(&statement.table, "UPDATE", catalog, context)?;
    let qualifier = target_qualifier(&table, statement.alias.as_deref());
    let ctes = statement.ctes.clone();
    let wanted = write_names::identity_references(Write::Update(&mut statement))?;
    let scope = match statement.from.as_mut() {
        Some(source) => bind_mutation_source(
            source,
            ctes,
            (&table, &qualifier, &wanted),
            catalog,
            context,
        )?,
        None => target_only_scope(&table, &qualifier, catalog, context)?,
    };
    let target = write_names::target(&table, statement.alias.as_deref(), &schema);
    let images = statement.returning_aliases.clone();
    super::mutations::expand_image_stars(&mut statement.returning, &schema, images.as_ref());
    write_names::resolve(
        Write::Update(&mut statement),
        target,
        &scope,
        images.as_ref(),
        (catalog, context),
    )?;
    let scope = scope.with_extra_fields(row_image_fields(
        &schema,
        statement.returning_aliases.as_ref(),
        false,
    ));
    let mut columns = statement
        .row_subqueries
        .iter()
        .map(|assignment| assignment.columns.clone())
        .collect::<Vec<_>>();
    bind_assignments(
        &mut statement.assignments,
        Some(&mut statement.array_targets),
        &mut columns,
        (&schema, &table),
        &scope,
        catalog,
        context,
    )?;
    for (assignment, columns) in statement.row_subqueries.iter_mut().zip(columns) {
        assignment.columns = columns;
    }
    untyped_nulls::validate_rows(&statement.row_subqueries, &schema, (catalog, context))?;
    bind_predicate(
        statement.filter.as_mut(),
        &scope,
        "UPDATE WHERE",
        catalog,
        context,
    )?;
    bind_returning(
        &mut statement.returning,
        (&schema, &qualifier),
        (statement.from.as_ref(), StarOrder::TargetFirst),
        &scope,
        catalog,
        context,
    )?;
    statement.table = IdentifierPath::parse(&table).map_err(CassieError::Planner)?;
    statement.alias = Some(qualifier);
    Ok(statement)
}

pub(super) fn bind_joined_delete(
    mut statement: DeleteStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<DeleteStatement, CassieError> {
    let (table, schema) = resolve_target(&statement.table, "DELETE", catalog, context)?;
    let qualifier = target_qualifier(&table, statement.alias.as_deref());
    let ctes = statement.ctes.clone();
    let wanted = write_names::identity_references(Write::Delete(&mut statement))?;
    let scope = match statement.using.as_mut() {
        Some(source) => bind_mutation_source(
            source,
            ctes,
            (&table, &qualifier, &wanted),
            catalog,
            context,
        )?,
        None => target_only_scope(&table, &qualifier, catalog, context)?,
    };
    let target = write_names::target(&table, statement.alias.as_deref(), &schema);
    let images = statement.returning_aliases.clone();
    super::mutations::expand_image_stars(&mut statement.returning, &schema, images.as_ref());
    write_names::resolve(
        Write::Delete(&mut statement),
        target,
        &scope,
        images.as_ref(),
        (catalog, context),
    )?;
    let scope = scope.with_extra_fields(row_image_fields(
        &schema,
        statement.returning_aliases.as_ref(),
        false,
    ));
    bind_predicate(
        statement.filter.as_mut(),
        &scope,
        "DELETE WHERE",
        catalog,
        context,
    )?;
    bind_returning(
        &mut statement.returning,
        (&schema, &qualifier),
        (statement.using.as_ref(), StarOrder::TargetFirst),
        &scope,
        catalog,
        context,
    )?;
    statement.table = IdentifierPath::parse(&table).map_err(CassieError::Planner)?;
    statement.alias = Some(qualifier);
    Ok(statement)
}
