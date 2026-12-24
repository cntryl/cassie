//! Binding for `TRUNCATE` and joined mutations: `UPDATE ... FROM`,
//! `DELETE ... USING` and `MERGE`.
//!
//! A joined mutation's source is bound once into a SELECT that projects each
//! source column under its qualified `relation.column` name; its expressions are
//! validated against the target joined to that source.

use super::super::boolean_contexts::{resolve_nested_source, retain_resolved_relations};
use super::super::{
    bind_select, coalesce_results::ResultTypes, resolve_relation_path, virtual_views, wildcard,
    BindingContext, Catalog, CollectionSchema, CteScope, Expr, HashMap, HashSet, SelectItem,
};
use super::write_names::{self, Write};
use crate::sql::ast::{
    CommonTableExpression, IdentifierPath, MergeAction, MergeStatement, MutationSource,
    MutationSourceField, QuerySource, ReturningAliases, SelectStatement, TruncateStatement,
    MERGE_ACTION_COLUMN,
};
use crate::types::{DataType, FieldSchema};
use cassie_runtime::CassieError;

pub(in crate::sql::binder) fn bind_truncate(
    mut statement: TruncateStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<TruncateStatement, CassieError> {
    for table in &mut statement.tables {
        let resolved = resolve_relation_path(table, catalog, context)?;
        if virtual_views::schema(&resolved).is_some() || catalog.get_view(&resolved).is_some() {
            return Err(cassie_runtime::DiagnosticError::new(
                "42809",
                format!(
                    "\"{}\" is not a table",
                    crate::catalog::local_name(&resolved)
                ),
            )
            .into());
        }
        if !catalog.exists(&resolved) {
            return Err(CassieError::CollectionNotFound(resolved));
        }
        *table = IdentifierPath::parse(&resolved).map_err(CassieError::Planner)?;
    }
    Ok(statement)
}

/// Resolves a writable mutation target and its schema.
pub(super) fn resolve_target(
    table: &IdentifierPath,
    operation: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(String, CollectionSchema), CassieError> {
    let resolved = resolve_relation_path(table, catalog, context)?;
    if resolved.is_empty() {
        return Err(CassieError::Planner(format!(
            "{operation} requires a target table"
        )));
    }
    if virtual_views::schema(&resolved).is_some() || catalog.get_view(&resolved).is_some() {
        return Err(CassieError::Unsupported(format!(
            "relation '{resolved}' is read-only"
        )));
    }
    let schema = catalog
        .get_schema(&resolved)
        .ok_or_else(|| CassieError::CollectionNotFound(resolved.clone()))?;
    Ok((resolved, schema))
}

/// The qualifier target columns carry in a joined mutation row: the alias, or
/// else the table's own name. The parser takes the quotes off a target, so a
/// name that needs them gets them back and a reference written with them
/// finds it.
#[must_use]
pub(crate) fn target_qualifier(table: &str, alias: Option<&str>) -> String {
    let name = alias.map_or_else(|| crate::catalog::local_name(table), str::to_string);
    crate::catalog::canonical_identifier_component(&name)
}

/// Refuses a source relation that is known by the target's name.
fn refuse_repeated_target(
    fields: &[MutationSourceField],
    table: &str,
    qualifier: &str,
) -> Result<(), CassieError> {
    let written = relation_key(qualifier);
    // A table that is a source without an alias keys its columns in lowercase.
    let own = crate::catalog::local_name(table);
    let folded = (qualifier == crate::catalog::canonical_identifier_component(&own))
        .then(|| crate::catalog::canonical_identifier_component(&own.to_ascii_lowercase()));
    let Some(field) = fields
        .iter()
        .find(|field| field.qualifier == written || folded.as_ref() == Some(&field.qualifier))
    else {
        return Ok(());
    };
    Err(cassie_runtime::DiagnosticError::new(
        "42712",
        format!(
            "table name \"{}\" specified more than once",
            field.qualifier.trim_matches('"')
        ),
    )
    .into())
}

fn select_over(source: QuerySource, ctes: Vec<CommonTableExpression>) -> SelectStatement {
    SelectStatement {
        source,
        ctes,
        recursive: false,
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![SelectItem::Wildcard],
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }
}

/// The bound joined scope of a mutation.
pub(super) struct JoinedScope {
    pub(super) types: ResultTypes,
    /// Bare column names both the target and a source relation declare.
    pub(super) ambiguous: HashSet<String>,
    /// The relations of the source.
    pub(super) sources: Vec<write_names::Relation>,
}

impl JoinedScope {
    pub(super) fn with_extra_fields(self, fields: Vec<FieldSchema>) -> Self {
        Self {
            types: self.types.with_extra_fields(fields),
            ambiguous: self.ambiguous,
            sources: self.sources,
        }
    }
}

/// Binds `source` into its qualified projection query and returns the scope
/// of the target joined to it.
pub(super) fn bind_mutation_source(
    source: &mut MutationSource,
    ctes: Vec<CommonTableExpression>,
    (table, qualifier, wanted): (&str, &str, &[(String, String)]),
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<JoinedScope, CassieError> {
    // The columns take their types from the source and the `WITH` queries, so
    // the sublinks there are typed first.
    let mut written = select_over(source.source.clone(), ctes);
    let outer = CteScope::default();
    super::super::subquery_types::annotate_source(&mut written, &outer, catalog, context);
    source.source = written.source.clone();
    super::super::output_names::name_source_columns(&mut source.source);
    let ctes = written.ctes.clone();
    let discovered = bind_select(written, catalog, &outer, context)?;
    let mut fields = Vec::new();
    source_leaves(
        &source.source,
        &discovered.ctes,
        (catalog, context),
        &mut fields,
    )?;
    refuse_repeated_target(&fields, table, qualifier)?;
    let ambiguous = catalog
        .get_schema(table)
        .map_or_else(HashSet::new, |schema| {
            super::ambiguity::ambiguous_columns(&schema, &fields)
        });
    let scope = (catalog, context);
    let sources = write_names::sources(&source.source, &ctes, &mut fields, wanted, scope);
    let mut select = select_over(source.source.clone(), ctes);
    select.projection = fields
        .iter()
        .map(|field| SelectItem::Column {
            name: field.qualified_name(),
            alias: Some(field.qualified_name()),
        })
        .collect();
    let bound = bind_select(select, catalog, &CteScope::default(), context)?;
    let joined = QuerySource::Join {
        left: Box::new(QuerySource::Aliased {
            source: Box::new(QuerySource::Collection(
                IdentifierPath::parse(table).map_err(CassieError::Planner)?,
            )),
            alias: qualifier.to_string(),
            column_aliases: Vec::new(),
        }),
        right: Box::new(bound.source.clone()),
        kind: crate::sql::ast::JoinKind::Inner,
        on: Expr::BoolLiteral(true),
        using: Vec::new(),
    };
    // Binding renamed the source's relations; the statement still names them.
    let named = fields.iter().map(|field| FieldSchema {
        name: field.qualified_name(),
        data_type: field.data_type.clone(),
        nullable: true,
    });
    let types = ResultTypes::for_source(&joined, &bound.ctes, catalog, context)?
        .with_extra_fields(named.collect());
    // Later typing reads the written source; have it read the same tables.
    let found = found_relations(&source.source, &bound.ctes, (catalog, context))?;
    retain_resolved_relations(&mut source.source, &found);
    source.query = Some(Box::new(bound));
    source.fields = fields;
    Ok(JoinedScope {
        types,
        ambiguous,
        sources,
    })
}

/// `source` with each table under the name that the search path finds.
fn found_relations(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
) -> Result<QuerySource, CassieError> {
    let queries = ctes.iter().map(|cte| cte.name.clone()).collect();
    let mut found = source.clone();
    resolve_nested_source(&mut found, &queries, catalog, context)?;
    Ok(found)
}

fn source_leaves(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
    out: &mut Vec<MutationSourceField>,
) -> Result<(), CassieError> {
    let found = |source: &QuerySource| found_relations(source, ctes, (catalog, context));
    match source {
        QuerySource::Join { left, right, .. } => {
            source_leaves(left, ctes, (catalog, context), out)?;
            source_leaves(right, ctes, (catalog, context), out)
        }
        QuerySource::Aliased {
            source: inner,
            alias,
            column_aliases,
        } => {
            let inner = found(inner)?;
            let mut columns = leaf_columns(&inner, ctes, catalog)?;
            if !column_aliases.is_empty() {
                columns = listed_columns(&inner, columns, column_aliases, ctes, catalog);
            }
            push_leaf(out, alias, columns);
            Ok(())
        }
        QuerySource::Collection(name) => {
            let columns = leaf_columns(&found(source)?, ctes, catalog)?;
            push_leaf(out, &collection_qualifier(name, ctes), columns);
            Ok(())
        }
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            let columns = leaf_columns(source, ctes, catalog)?;
            push_leaf(out, name, columns);
            Ok(())
        }
        QuerySource::Subquery { alias, .. } => {
            let columns = leaf_columns(&found(source)?, ctes, catalog)?;
            push_leaf(out, alias, columns);
            Ok(())
        }
        QuerySource::TableSample { source, .. } => {
            source_leaves(source, ctes, (catalog, context), out)
        }
        QuerySource::Values { .. } => Err(CassieError::Parse(
            "VALUES in FROM must have an alias".to_string(),
        )),
        QuerySource::SingleRow => Ok(()),
    }
}

/// The name that qualifies the columns of the table, view or `WITH` query
/// `name` where no alias hides it. A table name that is only valid in quotes
/// keeps them, as a reference to one of its columns does.
pub(super) fn collection_qualifier(
    name: &IdentifierPath,
    ctes: &[CommonTableExpression],
) -> String {
    if names_cte(ctes, name) {
        return name.to_string();
    }
    let folded = crate::catalog::local_name(name).to_ascii_lowercase();
    crate::catalog::canonical_identifier_component(&folded)
}

/// The key that qualifies the columns of the relation `name`. A quoted name
/// keeps its case.
pub(super) fn relation_key(name: &str) -> String {
    if name.starts_with('"') {
        crate::sql::ColumnIdentifierPath::reference_field_key(name)
    } else {
        name.to_ascii_lowercase()
    }
}

/// The `columns` of `source` under the names of its column list, without the
/// hidden row identities, which take no name.
fn listed_columns(
    source: &QuerySource,
    columns: Vec<(String, DataType)>,
    names: &[String],
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Vec<(String, DataType)> {
    let functions = HashMap::new();
    let mut scope = HashMap::new();
    for cte in ctes {
        if let Ok(fields) = wildcard::cte_row_fields(cte, &scope, catalog, &functions) {
            scope.insert(cte.name.clone(), fields);
        }
    }
    let held = wildcard::source_row_fields(source, &scope, catalog, &functions)
        .ok()
        .filter(|held| held.len() == columns.len())
        .unwrap_or_default();
    let mut names = names.iter().filter(|name| *name != "_id");
    columns
        .into_iter()
        .enumerate()
        .filter(|(index, _)| {
            !held
                .get(*index)
                .is_some_and(|field| field.name.eq_ignore_ascii_case("_id"))
        })
        .map(|(_, (column, data_type))| (names.next().cloned().unwrap_or(column), data_type))
        .collect()
}

fn push_leaf(
    out: &mut Vec<MutationSourceField>,
    qualifier: &str,
    columns: Vec<(String, DataType)>,
) {
    out.extend(
        columns
            .into_iter()
            .map(|(column, data_type)| MutationSourceField {
                qualifier: relation_key(qualifier),
                column,
                data_type,
                hidden: false,
            }),
    );
}

pub(super) fn names_cte(ctes: &[CommonTableExpression], name: &IdentifierPath) -> bool {
    crate::sql::cte_identity::reference_name(name)
        .is_some_and(|local| ctes.iter().any(|cte| cte.name == local))
}

fn leaf_columns(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Result<Vec<(String, DataType)>, CassieError> {
    if let QuerySource::Collection(name) = source {
        if let Some(local) =
            crate::sql::cte_identity::reference_name(name).filter(|_| names_cte(ctes, name))
        {
            return leaf_columns(&QuerySource::Cte(local.to_owned()), ctes, catalog);
        }
        if let Some(schema) = catalog.get_schema(name) {
            return Ok(schema
                .fields
                .into_iter()
                .map(|field| {
                    (
                        crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key(),
                        field.data_type,
                    )
                })
                .collect());
        }
    }
    let fields = wildcard::wildcard_output_fields(source, ctes, catalog, &HashMap::new())?;
    Ok(fields
        .into_iter()
        .map(|field| {
            let column = field
                .name
                .rsplit_once('.')
                .map_or(field.name.as_str(), |(_, column)| column)
                .to_string();
            (column, field.data_type)
        })
        .collect())
}

/// Fields a mutation row carries beyond its relations.
pub(super) fn row_image_fields(
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
    merge: bool,
) -> Vec<FieldSchema> {
    let mut fields = Vec::new();
    if merge {
        fields.push(FieldSchema {
            name: MERGE_ACTION_COLUMN.to_string(),
            data_type: DataType::Text,
            nullable: false,
        });
    }
    let default_aliases = ReturningAliases::default();
    let aliases = aliases.unwrap_or(&default_aliases);
    for qualifier in [&aliases.old, &aliases.new] {
        for field in &schema.fields {
            fields.push(FieldSchema {
                name: format!(
                    "{qualifier}.{}",
                    crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key()
                ),
                data_type: field.data_type.clone(),
                nullable: true,
            });
        }
    }
    fields
}

/// Replaces `merge_action()` with the row entry that carries it and names the
/// output column like PostgreSQL does.
pub(super) fn rewrite_merge_action(returning: &mut [SelectItem]) {
    for item in returning {
        match item {
            SelectItem::Function { function, alias } if is_merge_action(function) => {
                *item = SelectItem::Column {
                    name: MERGE_ACTION_COLUMN.to_string(),
                    alias: Some(alias.clone().unwrap_or_else(|| "merge_action".to_string())),
                };
            }
            SelectItem::Expr { expr, alias } => {
                if let Expr::Function(function) = expr {
                    if is_merge_action(function) && alias.is_none() {
                        *alias = Some("merge_action".to_string());
                    }
                }
                *expr = replace_merge_action(expr);
            }
            _ => {}
        }
    }
}

fn is_merge_action(function: &crate::sql::ast::FunctionCall) -> bool {
    function.args.is_empty()
        && matches!(
            function.name.to_ascii_lowercase().as_str(),
            "merge_action" | "pg_catalog.merge_action"
        )
}

fn replace_merge_action(expr: &Expr) -> Expr {
    match expr {
        Expr::Function(function) if is_merge_action(function) => {
            Expr::Column(MERGE_ACTION_COLUMN.to_string())
        }
        _ => expr.map_children(replace_merge_action),
    }
}

/// Validates `SET` targets and values against the target and joined scope.
pub(super) fn bind_assignments(
    assignments: &mut [(String, Expr)],
    mut array_targets: Option<&mut [crate::sql::ast::UpdateTarget]>,
    row_subquery_columns: &mut [Vec<String>],
    target: (&CollectionSchema, &str),
    scope: &JoinedScope,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let (schema, table) = target;
    let mut seen = HashSet::new();
    let mut resolve = |column: &mut String| -> Result<DataType, CassieError> {
        let requested = column.trim().to_string();
        let declared = schema
            .fields
            .iter()
            .find(|field| {
                crate::sql::ColumnIdentifierPath::parse(&requested)
                    .is_ok_and(|reference| reference.matches_field_name(&field.name))
            })
            .ok_or_else(|| {
                CassieError::UndefinedColumn(format!(
                    "column \"{requested}\" of relation \"{}\" does not exist",
                    crate::catalog::local_name(table)
                ))
            })?;
        if !seen.insert(declared.name.clone()) {
            return Err(CassieError::Parse(format!(
                "multiple assignments to same column \"{requested}\""
            )));
        }
        column.clone_from(&declared.name);
        Ok(declared.data_type.clone())
    };
    for (assignment_index, (column, expression)) in assignments.iter_mut().enumerate() {
        let data_type = resolve(column)?;
        if expression.is_default_assignment() {
            continue;
        }
        let mut expected_type = data_type.clone();
        if let Some(array_target) = array_targets.as_deref_mut().and_then(|targets| {
            targets
                .iter_mut()
                .find(|target| target.assignment_index == assignment_index)
        }) {
            let DataType::Array(element_type) = &data_type else {
                return Err(CassieError::Parse(format!(
                    "UPDATE subscript target '{column}' is not an array"
                )));
            };
            let mut is_slice = false;
            for subscript in &mut array_target.subscripts {
                match subscript {
                    crate::sql::ast::ArraySubscript::Index(index) => {
                        super::super::boolean_contexts::validate_value(
                            index,
                            &scope.types,
                            Some(&DataType::Int),
                            catalog,
                            context,
                        )?;
                    }
                    crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                        is_slice = true;
                        for bound in lower.iter_mut().chain(upper.iter_mut()) {
                            super::super::boolean_contexts::validate_value(
                                bound,
                                &scope.types,
                                Some(&DataType::Int),
                                catalog,
                                context,
                            )?;
                        }
                    }
                }
            }
            expected_type = if is_slice {
                data_type.clone()
            } else {
                element_type.as_ref().clone()
            };
        }
        let relations = super::ambiguity::Relations::new(catalog, context);
        super::ambiguity::check_expr(expression, &scope.ambiguous, &relations)?;
        super::super::boolean_contexts::validate_value(
            expression,
            &scope.types,
            Some(&expected_type),
            catalog,
            context,
        )?;
    }
    for columns in row_subquery_columns {
        for column in columns {
            resolve(column)?;
        }
    }
    Ok(())
}

pub(super) fn bind_predicate(
    predicate: Option<&mut Expr>,
    scope: &JoinedScope,
    label: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Some(predicate) = predicate else {
        return Ok(());
    };
    let relations = super::ambiguity::Relations::new(catalog, context);
    super::ambiguity::check_expr(predicate, &scope.ambiguous, &relations)?;
    super::super::boolean_contexts::validate_predicate(
        predicate,
        &scope.types,
        label,
        catalog,
        context,
    )
}

pub(super) fn bind_returning(
    returning: &mut Vec<SelectItem>,
    target: (&CollectionSchema, &str),
    source: Option<&MutationSource>,
    scope: &JoinedScope,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let relations = super::ambiguity::Relations::new(catalog, context);
    super::ambiguity::check_returning(returning, &scope.ambiguous, &relations)?;
    expand_returning_wildcard(returning, target, source);
    for item in returning.iter() {
        scope.types.item(item)?;
    }
    super::super::boolean_bindings::validate_items(returning, &scope.types, catalog, context)
}

/// Whether `name` is the wildcard of `relation`, or a bare one whose qualifier
/// has been removed already.
pub(super) fn names_every_column(name: &str, relation: &str) -> bool {
    name == "*"
        || name.strip_suffix(".*").is_some_and(|written| {
            let written = crate::catalog::qualifier_variants(written);
            written.first().is_some_and(|written| {
                crate::catalog::qualifier_variants(relation).contains(written)
            })
        })
}

/// Whether `relation.*` lists the target, and which source columns it lists. A
/// relation that is spelled as written comes before one that differs in case.
fn wildcard_relations<'a>(
    name: &str,
    target: &str,
    source_fields: &'a [MutationSourceField],
) -> (bool, Vec<&'a MutationSourceField>) {
    let written = name
        .strip_suffix(".*")
        .and_then(|written| crate::sql::ColumnIdentifierPath::parse(written).ok())
        .filter(|path| !path.is_qualified())
        .map(|path| path.field_lookup_key());
    let spelled = |key: &str| written.as_deref() == Some(key);
    let target = relation_key(target);
    let exact = spelled(&target) || source_fields.iter().any(|field| spelled(&field.qualifier));
    let names = |key: &str| {
        if exact {
            spelled(key)
        } else {
            names_every_column(name, key)
        }
    };
    (
        names(&target),
        source_fields
            .iter()
            .filter(|field| names(&field.qualifier))
            .collect(),
    )
}

/// `RETURNING *` names every target column, then every source column, and
/// `RETURNING relation.*` those of one relation.
fn expand_returning_wildcard(
    returning: &mut Vec<SelectItem>,
    (schema, qualifier): (&CollectionSchema, &str),
    source: Option<&MutationSource>,
) {
    let source_fields = source.map_or(&[][..], |source| source.fields.as_slice());
    let mut expanded = Vec::with_capacity(returning.len());
    for item in returning.drain(..) {
        let (of_target, of_source) = match &item {
            SelectItem::Wildcard => (true, source_fields.iter().collect::<Vec<_>>()),
            SelectItem::Column { name, .. } if name.ends_with(".*") => {
                wildcard_relations(name, qualifier, source_fields)
            }
            _ => (false, Vec::new()),
        };
        if !of_target && of_source.is_empty() {
            expanded.push(item);
            continue;
        }
        for field in schema.fields.iter().filter(|_| of_target) {
            let column =
                crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
            expanded.push(SelectItem::Column {
                name: format!("{qualifier}.{column}"),
                alias: Some(field.name.clone()),
            });
        }
        for field in of_source.into_iter().filter(|field| !field.hidden) {
            expanded.push(SelectItem::Column {
                name: field.qualified_name(),
                alias: Some(field.column.clone()),
            });
        }
    }
    *returning = expanded;
}

pub(in crate::sql::binder) fn bind_merge(
    mut statement: MergeStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<MergeStatement, CassieError> {
    let (table, schema) = resolve_target(&statement.table, "MERGE", catalog, context)?;
    let qualifier = target_qualifier(&table, statement.alias.as_deref());
    infer_row_image_aliases(
        &statement.returning,
        &mut statement.returning_aliases,
        &qualifier,
    );
    let ctes = std::mem::take(&mut statement.ctes);
    let wanted = write_names::identity_references(Write::Merge(&statement))?;
    let scope = bind_mutation_source(
        &mut statement.source,
        ctes,
        (&table, &qualifier, &wanted),
        catalog,
        context,
    )?;
    write_names::check(
        Write::Merge(&statement),
        write_names::target(&table, statement.alias.as_deref(), &schema),
        &scope.sources,
        statement.returning_aliases.as_ref(),
    )?;
    let scope = scope.with_extra_fields(row_image_fields(
        &schema,
        statement.returning_aliases.as_ref(),
        true,
    ));
    let relations = super::ambiguity::Relations::new(catalog, context);
    super::ambiguity::check_expr(&statement.on, &scope.ambiguous, &relations)?;
    super::super::boolean_contexts::validate_predicate(
        &mut statement.on,
        &scope.types,
        "MERGE ON",
        catalog,
        context,
    )?;
    for clause in &mut statement.clauses {
        bind_predicate(
            clause.condition.as_mut(),
            &scope,
            "MERGE WHEN",
            catalog,
            context,
        )?;
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                let mut columns = row_subqueries
                    .iter()
                    .map(|assignment| assignment.columns.clone())
                    .collect::<Vec<_>>();
                bind_assignments(
                    assignments,
                    None,
                    &mut columns,
                    (&schema, &table),
                    &scope,
                    catalog,
                    context,
                )?;
                for (assignment, columns) in row_subqueries.iter_mut().zip(columns) {
                    assignment.columns = columns;
                }
            }
            MergeAction::Insert {
                columns, values, ..
            } => bind_merge_insert(
                columns,
                values.as_mut(),
                &schema,
                &table,
                &scope,
                catalog,
                context,
            )?,
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    rewrite_merge_action(&mut statement.returning);
    bind_returning(
        &mut statement.returning,
        (&schema, &qualifier),
        Some(&statement.source),
        &scope,
        catalog,
        context,
    )?;
    statement.table = IdentifierPath::parse(&table).map_err(CassieError::Planner)?;
    statement.alias = Some(qualifier);
    Ok(statement)
}

fn bind_merge_insert(
    columns: &mut [String],
    values: Option<&mut Vec<Expr>>,
    schema: &CollectionSchema,
    table: &str,
    scope: &JoinedScope,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let mut seen = HashSet::new();
    let mut types = Vec::with_capacity(columns.len());
    for column in columns.iter_mut() {
        let declared = schema
            .fields
            .iter()
            .find(|field| {
                crate::sql::ColumnIdentifierPath::parse(column)
                    .is_ok_and(|reference| reference.matches_field_name(&field.name))
            })
            .ok_or_else(|| {
                CassieError::UndefinedColumn(format!(
                    "column \"{column}\" of relation \"{}\" does not exist",
                    crate::catalog::local_name(table)
                ))
            })?;
        if !seen.insert(declared.name.clone()) {
            return Err(cassie_runtime::DiagnosticError::new(
                "42701",
                format!("column \"{column}\" specified more than once"),
            )
            .into());
        }
        column.clone_from(&declared.name);
        types.push(declared.data_type.clone());
    }
    let Some(values) = values else {
        return Ok(());
    };
    if columns.is_empty() && values.len() > schema.fields.len() {
        return Err(CassieError::Parse(
            "INSERT has more expressions than target columns".to_string(),
        ));
    }
    for (index, value) in values.iter_mut().enumerate() {
        if value.is_default_assignment() {
            continue;
        }
        let expected = types.get(index).cloned().or_else(|| {
            schema
                .fields
                .get(index)
                .map(|field| field.data_type.clone())
        });
        super::super::boolean_contexts::validate_value(
            value,
            &scope.types,
            expected.as_ref(),
            catalog,
            context,
        )?;
    }
    Ok(())
}

/// PostgreSQL 18 names the row images `old` and `new` without a `WITH` clause
/// unless the target itself carries one of those names.
pub(in crate::sql::binder) fn infer_row_image_aliases(
    returning: &[SelectItem],
    aliases: &mut Option<ReturningAliases>,
    target_qualifier: &str,
) {
    if aliases.is_some()
        || ["old", "new"].iter().any(|name| {
            target_qualifier
                .trim_matches('"')
                .eq_ignore_ascii_case(name)
        })
    {
        return;
    }
    let defaults = ReturningAliases::default();
    let references = |name: &str| {
        crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|column| {
            let field = column.field_lookup_key();
            column
                .lookup_key()
                .strip_suffix(&format!(".{field}"))
                .is_some_and(|qualifier| qualifier == defaults.old || qualifier == defaults.new)
        })
    };
    let expression_references = |expr: &Expr| {
        expr.any_descendant_or_self(
            &mut |node| matches!(node, Expr::Column(name) if references(name)),
        )
    };
    let found = returning.iter().any(|item| match item {
        SelectItem::Column { name, .. } => references(name),
        SelectItem::Expr { expr, .. } => expression_references(expr),
        SelectItem::Function { function, .. } => function.args.iter().any(expression_references),
        SelectItem::Wildcard | SelectItem::WindowFunction { .. } => false,
    });
    if found {
        *aliases = Some(defaults);
    }
}
