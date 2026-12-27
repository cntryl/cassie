//! Binding for `TRUNCATE` and joined mutations: `UPDATE ... FROM`,
//! `DELETE ... USING` and `MERGE`.
//!
//! A joined mutation's source is bound once into a SELECT that projects each
//! source column under its qualified `relation.column` name; its expressions are
//! validated against the target joined to that source.

use super::super::boolean_bindings::{row_image_fields, source_types};
use super::super::boolean_contexts::{resolve_nested_source, retain_resolved_relations};
use super::super::outer_refs::untyped_nulls;
use super::super::sequence_relations::{truncated_relation, written_relation};
use super::super::{
    bind_select, coalesce_results::ResultTypes, virtual_views, wildcard, BindingContext, Catalog,
    CollectionSchema, CteScope, Expr, HashMap, HashSet, SelectItem,
};
use super::source_columns::{column_reference, readable_columns, source_leaves};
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
        let resolved = truncated_relation(table, catalog, context)?;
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
    let resolved = written_relation(table, catalog, context)?;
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
    qualifier: &str,
) -> Result<(), CassieError> {
    let written = relation_key(qualifier);
    let Some(field) = fields.iter().find(|field| field.qualifier == written) else {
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
    /// The `WITH` queries of the statement.
    pub(super) ctes: Vec<CommonTableExpression>,
}

impl JoinedScope {
    pub(super) fn with_extra_fields(self, fields: Vec<FieldSchema>) -> Self {
        Self {
            types: self.types.with_extra_fields(fields),
            ambiguous: self.ambiguous,
            sources: self.sources,
            ctes: self.ctes,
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
    let mut held = Vec::new();
    source_leaves(
        (&source.source, Some(&discovered.source)),
        &discovered.ctes,
        (catalog, context),
        &mut held,
    )?;
    let (mut fields, slots) = readable_columns(held);
    refuse_repeated_target(&fields, qualifier)?;
    let mut ambiguous = catalog
        .get_schema(table)
        .map_or_else(HashSet::new, |schema| {
            super::ambiguity::ambiguous_columns(&schema, &fields)
        });
    ambiguous.extend(super::ambiguity::repeated_source_columns(
        &source.source,
        &fields,
    ));
    let scope = (catalog, context);
    let sources = write_names::sources(&source.source, &ctes, &mut fields, wanted, scope);
    let untyped = untyped_nulls::source_columns(&source.source, &ctes, scope);
    let mut select = select_over(source.source.clone(), ctes);
    select.projection = fields
        .iter()
        .enumerate()
        .map(|(index, field)| SelectItem::Column {
            // The row identities that the write names come after the columns.
            name: slots
                .get(index)
                .cloned()
                .unwrap_or_else(|| field.qualified_name()),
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
        using: Box::default(),
    };
    let types = ResultTypes::for_source(&joined, &bound.ctes, catalog, context)?;
    if wildcard::source_consumes_outer_fields(&source.source) {
        type_lateral_fields(&mut fields, &types);
    }
    // Binding renamed the source's relations; the statement still names them.
    let named = fields.iter().map(|field| FieldSchema {
        name: field.qualified_name(),
        data_type: field.data_type.clone(),
        nullable: true,
    });
    let types = types
        .with_extra_fields(named.collect())
        .with_untyped_nulls(untyped);
    // Later typing reads the written source; have it read the same tables.
    let found = found_relations(&source.source, &bound.ctes, (catalog, context))?;
    retain_resolved_relations(&mut source.source, &found);
    let ctes = bound.ctes.clone();
    source.query = Some(Box::new(bound));
    source.fields = fields;
    Ok(JoinedScope {
        types,
        ambiguous,
        sources,
        ctes,
    })
}

/// Gives the columns of a `LATERAL` query the types that they have beside the other
/// relations. Alone, a query cannot tell the type of a column of another relation.
fn type_lateral_fields(fields: &mut [MutationSourceField], types: &ResultTypes) {
    for field in fields.iter_mut().filter(|field| !field.hidden) {
        if let Some(data_type) = types.expression_type(&Expr::Column(field.qualified_name())) {
            field.data_type = data_type;
        }
    }
}

/// `source` with each table under the name that the search path finds.
pub(super) fn found_relations(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
) -> Result<QuerySource, CassieError> {
    let queries = ctes.iter().map(|cte| cte.name.clone()).collect();
    let mut found = source.clone();
    resolve_nested_source(&mut found, &queries, catalog, context)?;
    Ok(found)
}

/// The name that qualifies the columns of the table, view or `WITH` query
/// `name` where no alias hides it. A table name that is only valid in quotes
/// keeps them and its case, as a reference to one of its columns does.
pub(super) fn collection_qualifier(
    name: &IdentifierPath,
    ctes: &[CommonTableExpression],
) -> String {
    if names_cte(ctes, name) {
        return name.to_string();
    }
    crate::catalog::canonical_identifier_component(&crate::catalog::local_name(name))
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

/// The visible `columns` of `source` under the positional names of its column
/// list. A name spelling `_id` is ordinary visible output here.
pub(super) fn listed_columns(
    _source: &QuerySource,
    columns: Vec<(String, DataType)>,
    names: &[String],
    _ctes: &[CommonTableExpression],
    _catalog: &Catalog,
) -> Vec<(String, DataType)> {
    let mut names = names.iter();
    columns
        .into_iter()
        .map(|(column, data_type)| (names.next().cloned().unwrap_or(column), data_type))
        .collect()
}

pub(super) fn push_leaf(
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

/// The columns of one relation of a write's source, each named as a reference to
/// it is keyed: `"Num"` with its quotes.
pub(super) fn leaf_columns(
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
                .map_or(field.name.as_str(), |(_, column)| column);
            (
                crate::sql::ColumnIdentifierPath::stored_field_key(column),
                field.data_type,
            )
        })
        .collect())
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

/// Validates the subscripts of one `SET` target and returns the type of its value.
fn bind_subscripts(
    target: &mut crate::sql::ast::UpdateTarget,
    column: &str,
    data_type: DataType,
    scope: &JoinedScope,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<DataType, CassieError> {
    use crate::sql::ast::ArraySubscript;
    if data_type == DataType::Jsonb {
        for subscript in &mut target.subscripts {
            let ArraySubscript::Index(index) = subscript else {
                return Err(cassie_runtime::DiagnosticError::new(
                    "42804",
                    "JSONB subscripting does not support slices",
                )
                .into());
            };
            super::super::boolean_contexts::validate_expression_for_subscript(
                index,
                &scope.types,
                catalog,
                context,
            )?;
        }
        return Ok(data_type);
    }
    let DataType::Array(element_type) = &data_type else {
        return Err(CassieError::Parse(format!(
            "UPDATE subscript target '{column}' is not an array"
        )));
    };
    let mut is_slice = false;
    for subscript in &mut target.subscripts {
        let bounds = match subscript {
            ArraySubscript::Index(index) => vec![index],
            ArraySubscript::Slice { lower, upper } => {
                is_slice = true;
                lower.iter_mut().chain(upper.iter_mut()).collect()
            }
        };
        for bound in bounds {
            super::super::boolean_contexts::validate_value(
                bound,
                &scope.types,
                Some(&DataType::Int),
                catalog,
                context,
            )?;
        }
    }
    if is_slice {
        Ok(data_type)
    } else {
        Ok(element_type.as_ref().clone())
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
            expected_type =
                bind_subscripts(array_target, column, data_type, scope, catalog, context)?;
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
    source: (Option<&MutationSource>, StarOrder),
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

/// Which relation a bare `RETURNING *` lists first.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StarOrder {
    /// `UPDATE` and `DELETE`.
    TargetFirst,
    /// `MERGE`.
    SourceFirst,
}

/// `RETURNING *` names every column of the target and of the source, and
/// `RETURNING relation.*` those of one relation.
fn expand_returning_wildcard(
    returning: &mut Vec<SelectItem>,
    (schema, qualifier): (&CollectionSchema, &str),
    (source, order): (Option<&MutationSource>, StarOrder),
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
        let target_items = schema.fields.iter().filter(|_| of_target).map(|field| {
            let column =
                crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
            SelectItem::Column {
                name: format!("{qualifier}.{column}"),
                alias: Some(field.name.clone()),
            }
        });
        let source_items = of_source
            .into_iter()
            .filter(|field| !field.hidden)
            .map(|field| SelectItem::Column {
                name: column_reference(field, source_fields),
                alias: Some(write_names::stored_spelling(&field.column)),
            });
        if order == StarOrder::SourceFirst && matches!(item, SelectItem::Wildcard) {
            expanded.extend(source_items.chain(target_items));
        } else {
            expanded.extend(target_items.chain(source_items));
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
    let wanted = write_names::identity_references(Write::Merge(&mut statement))?;
    let scope = bind_mutation_source(
        &mut statement.source,
        ctes,
        (&table, &qualifier, &wanted),
        catalog,
        context,
    )?;
    let target = write_names::target(&table, statement.alias.as_deref(), &schema);
    let images = statement.returning_aliases.clone();
    expand_image_stars(&mut statement.returning, &schema, images.as_ref());
    write_names::resolve(
        Write::Merge(&mut statement),
        target,
        &scope,
        images.as_ref(),
        (catalog, context),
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
                untyped_nulls::validate_rows(row_subqueries, &schema, (catalog, context))?;
            }
            MergeAction::Insert {
                columns, values, ..
            } => bind_merge_insert(
                columns,
                values.as_mut(),
                (&schema, &table),
                // A source row without a target row has no column of the target.
                &source_types(&statement.source, catalog, context, &[])?,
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
        (Some(&statement.source), StarOrder::SourceFirst),
        &scope,
        catalog,
        context,
    )?;
    statement.table = IdentifierPath::parse(&table).map_err(CassieError::Planner)?;
    statement.alias = Some(qualifier);
    Ok(statement)
}

pub(in crate::sql::binder) fn bind_merge_insert(
    columns: &mut [String],
    values: Option<&mut Vec<Expr>>,
    (schema, table): (&CollectionSchema, &str),
    source: &ResultTypes,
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
            source,
            expected.as_ref(),
            catalog,
            context,
        )?;
    }
    Ok(())
}

/// Expand only explicit row-image stars. A bare star still lists the target and
/// the source in the order of the particular write.
pub(super) fn expand_image_stars(
    items: &mut Vec<SelectItem>,
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
) {
    let Some(aliases) = aliases else { return };
    let mut expanded = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        if let SelectItem::Column { name, .. } = &item {
            if let Some(qualifier) = name
                .strip_suffix(".*")
                .filter(|name| *name == aliases.old || *name == aliases.new)
            {
                expanded.extend(schema.fields.iter().map(|field| {
                    let column =
                        crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
                    SelectItem::Column {
                        name: format!("{qualifier}.{column}"),
                        alias: Some(field.name.clone()),
                    }
                }));
                continue;
            }
        }
        expanded.push(item);
    }
    *items = expanded;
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
        if let Some(qualifier) = name.strip_suffix(".*") {
            return qualifier == defaults.old || qualifier == defaults.new;
        }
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

#[cfg(test)]
mod relation_shape_tests {
    use super::listed_columns;
    use crate::catalog::Catalog;
    use crate::sql::ast::QuerySource;
    use crate::types::DataType;

    #[test]
    fn should_keep_an_explicit_mutation_source_column_named_underscore_id() {
        // Arrange
        let columns = vec![("_id".to_owned(), DataType::Int)];

        // Act
        let listed = listed_columns(&QuerySource::SingleRow, columns, &[], &[], &Catalog::new());

        // Assert
        assert_eq!(listed, [("_id".to_owned(), DataType::Int)]);
    }

    #[test]
    fn should_keep_a_mutation_column_list_position_named_underscore_id() {
        // Arrange
        let columns = vec![
            ("first".to_owned(), DataType::Text),
            ("second".to_owned(), DataType::Int),
        ];
        let names = ["leading".to_owned(), "_id".to_owned()];

        // Act
        let listed = listed_columns(
            &QuerySource::SingleRow,
            columns,
            &names,
            &[],
            &Catalog::new(),
        );

        // Assert
        assert_eq!(
            listed,
            [
                ("leading".to_owned(), DataType::Text),
                ("_id".to_owned(), DataType::Int),
            ]
        );
    }
}
