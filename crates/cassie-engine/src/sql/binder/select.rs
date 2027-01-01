use super::table_functions::bind as bind_table_function;
pub(super) use super::table_functions::columns as table_function_columns;
use super::{
    mem, qualified_fields, resolve_relation_path, validate_expression_in_scope,
    validate_expression_operand_families, validate_expression_references, validate_functions,
    validate_order_by_references, validate_projection_references, validate_select_operand_families,
    virtual_views, BindingContext, Catalog, CteQuery, CteScope, DataType, HashMap, HashSet,
    QuerySource, QueryStatement, Schema, SelectItem, SelectSet, SelectStatement,
};
use crate::sql::ast::IdentifierPath;
use crate::sql::ast::{Expr, JoinKind, TableSampleMethod};
use crate::types::row_identity::{
    is_legacy_id_column, is_row_identity_column, LEGACY_ID_COLUMN, ROW_IDENTITY_COLUMN,
};
use cassie_runtime::CassieError;
pub(super) use cte_columns::bind_declarations;

use std::borrow::Cow;

#[path = "cte_columns.rs"]
mod cte_columns;

pub(super) fn bind_select(
    select: SelectStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<SelectStatement, CassieError> {
    bind_select_with_lateral_fields(select, catalog, outer_scope, &HashSet::new(), context)
}

pub(super) fn bind_select_with_lateral_fields(
    select: SelectStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    lateral_fields: &HashSet<String>,
    context: &BindingContext,
) -> Result<SelectStatement, CassieError> {
    let mut scope = outer_scope.clone();
    let mut select = select;
    let ctes = mem::take(&mut select.ctes);
    let set = mem::take(&mut select.set);
    let bound_ctes = cte_columns::bind_declarations(
        ctes,
        select.recursive,
        catalog,
        &mut scope,
        lateral_fields,
        context,
    )?;

    super::values::validate_aliases(&select.source)?;
    super::aliases::join_using::resolve_natural(&mut select.source, catalog, &scope, context)?;
    super::aliases::join_using::refuse_repeated_names(&select.source, catalog, &scope)?;
    cte_columns::preserve_implicit_qualifiers(&mut select.source, &scope);
    super::quoted_relations::alias_quoted_tables(&mut select, catalog, &scope, context);
    super::aliases::allocate_scope(&mut select, catalog, &scope, context)?;
    let source = bind_query_source_with_lateral_fields(
        select.source.clone(),
        catalog,
        &scope,
        LateralScope {
            enclosing: lateral_fields,
            preceding: &HashSet::new(),
        },
        context,
    )?;
    select.source = source;
    select.ctes = bound_ctes;
    super::aliases::join_using::lower_select(&mut select, catalog, &scope, context)?;
    // Positions are counted over the list as written, before a name reads an output.
    let positions = super::order_positions::written(&select, catalog, &scope)?;
    super::aliases::order_outputs::read_output_names(
        &mut select,
        catalog,
        &scope,
        lateral_fields,
        set.is_some(),
    )?;
    super::aliases::lower_select(&mut select, catalog, &scope, lateral_fields, set.is_some())?;
    let own_fields = source_fields(catalog, &select.source, &scope)?;
    if let Some(positions) = positions {
        positions.resolve(&mut select, set.is_some(), &own_fields)?;
    }
    let grouped_fields = (!lateral_fields.is_empty()).then(|| own_fields.clone());
    let known_fields = super::references::fields_with_outer_scope(own_fields, lateral_fields);
    if let Some(own_fields) = &grouped_fields {
        let fields = (&known_fields, own_fields);
        super::quoted_relations::strip_correlated_own_qualifiers(&mut select, fields, &scope);
    } else {
        super::own_qualifier::strip_select_own_qualifiers(&mut select, catalog, context);
    }

    let field_types =
        crate::sql::source_field_type_map_with_ctes(&select.source, &select.ctes, catalog);
    super::json_predicates::rewrite_select(&mut select, &field_types)?;
    super::enum_literals::rewrite_select(&mut select, &field_types)?;
    super::case_unify::unify_select_case_results(&mut select, &field_types);
    super::boolean_contexts::qualify_declared_boolean_functions(&mut select, catalog, context)?;

    let projection_aliases =
        super::grouped_projection::prepare(&mut select, &known_fields, catalog, &scope)?;
    if set.is_some() {
        super::aliases::order_outputs::place_set_order_names(&mut select)?;
    }
    validate_bound_select_references(
        &select,
        (&known_fields, grouped_fields.as_ref()),
        &projection_aliases,
        super::references::ReferenceScope::new(&scope, catalog, context),
    )?;
    // The `ORDER BY` of a set operation orders its result, not what its first
    // query is distinct on.
    if set.is_none() {
        super::aliases::order_outputs::order_by_distinct_keys(&mut select, &known_fields)?;
    }
    super::boolean_contexts::validate_select(&mut select, catalog, context, outer_scope)?;
    validate_select_operand_families(&select, catalog)?;
    super::coalesce_results::validate_select(&select, catalog, context, outer_scope)?;

    if let Some(set) = set {
        bind_set_operand(&mut select, *set, catalog, &scope, lateral_fields, context)?;
    }

    validate_functions(&select, catalog, context)?;
    super::search_field_case::canonicalize_search_field_arguments(&mut select, catalog);

    Ok(select)
}

fn bind_set_operand(
    select: &mut SelectStatement,
    set: SelectSet,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_fields: &HashSet<String>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    // The right branch of a lateral derived table sees the same outer-row columns.
    let right =
        bind_select_with_lateral_fields(*set.right, catalog, scope, lateral_fields, context)?;
    select.set = Some(Box::new(SelectSet {
        operator: set.operator,
        right: Box::new(right),
    }));
    super::set_width::validate_set_operand_widths(select, catalog)?;
    super::set_width::validate_set_operand_types(select, catalog, context, scope)?;
    super::set_width::convert_set_instants(select, catalog, context, scope)
}

/// Checks the names of `select` against all known fields and, when some of
/// them belong to an outer query, the fields of its own source.
fn validate_bound_select_references(
    select: &SelectStatement,
    (known_fields, own_fields): (&HashSet<String>, Option<&HashSet<String>>),
    projection_aliases: &HashSet<String>,
    scope: super::references::ReferenceScope<'_, '_>,
) -> Result<(), CassieError> {
    validate_projection_references(&select.projection, known_fields, scope)?;
    // Grouping is checked once every name is known, so an unknown one is 42703.
    // A name of an outer relation is not unknown: the query is bound again
    // with the outer row, and must be grouped whatever that holds.
    match validate_clause_references(select, known_fields, projection_aliases, scope) {
        Err(CassieError::UndefinedColumn(name)) if names_other_relation(&name, known_fields) => {
            let own_fields = own_fields.or(Some(known_fields));
            super::grouped_projection::validate(select, projection_aliases, own_fields)?;
            Err(CassieError::UndefinedColumn(name))
        }
        Err(error) => Err(error),
        Ok(()) => super::grouped_projection::validate(select, projection_aliases, own_fields),
    }
}

/// Whether `name` is qualified by a relation that has none of `fields`.
fn names_other_relation(name: &str, fields: &HashSet<String>) -> bool {
    name.rfind('.').is_some_and(|dot| {
        let qualifier = &name[..=dot];
        !fields.iter().any(|field| field.starts_with(qualifier))
    })
}

fn validate_clause_references(
    select: &SelectStatement,
    known_fields: &HashSet<String>,
    projection_aliases: &HashSet<String>,
    scope: super::references::ReferenceScope<'_, '_>,
) -> Result<(), CassieError> {
    validate_expression_references(
        select.filter.as_ref(),
        known_fields,
        projection_aliases,
        false,
        scope,
    )?;
    for group_expr in &select.group_by {
        validate_expression_in_scope(group_expr, known_fields, projection_aliases, false, scope)?;
    }
    for distinct_expr in &select.distinct_on {
        validate_expression_in_scope(
            distinct_expr,
            known_fields,
            projection_aliases,
            false,
            scope,
        )?;
    }
    validate_expression_references(
        select.having.as_ref(),
        known_fields,
        projection_aliases,
        false,
        scope,
    )?;
    super::pagination_references::validate(select, known_fields, projection_aliases)?;
    validate_order_by_references(&select.order, known_fields, projection_aliases, scope)
}

pub(super) fn validate_recursive_cte_shape(
    base: &crate::sql::ast::ParsedStatement,
    recursive: &crate::sql::ast::ParsedStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    cte_name: &str,
    aliases: &[String],
    context: &BindingContext,
) -> Result<(), CassieError> {
    let QueryStatement::Select(base_select) = &base.statement else {
        return Err(CassieError::Planner(
            "recursive CTE anchor must be a SELECT statement".into(),
        ));
    };
    let QueryStatement::Select(recursive_select) = &recursive.statement else {
        return Err(CassieError::Planner(
            "recursive CTE term must be a SELECT statement".into(),
        ));
    };
    if base_select.set.is_some() || recursive_select.set.is_some() {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' has unsupported nested set operation"
        )));
    }

    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let outer_schemas = outer_scope
        .iter()
        .map(|(name, binding)| {
            (
                name.clone(),
                Schema {
                    fields: binding.row_fields.clone(),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let mut base_schema = super::inference::infer_select_schema_with_scope(
        base_select,
        catalog,
        &outer_schemas,
        &user_functions,
    )?;
    if base_schema.fields.len() != aliases.len() {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' column count mismatch: {} != {}",
            base_schema.fields.len(),
            aliases.len()
        )));
    }
    for (field, alias) in base_schema.fields.iter_mut().zip(aliases) {
        field.name.clone_from(alias);
    }
    let mut recursive_schemas = outer_schemas;
    recursive_schemas.insert(cte_name.to_owned(), base_schema.clone());
    let recursive_schema = super::inference::infer_select_schema_with_scope(
        recursive_select,
        catalog,
        &recursive_schemas,
        &user_functions,
    )?;

    if base_schema.fields.len() != recursive_schema.fields.len() {
        return Err(CassieError::Planner(format!(
            "recursive CTE '{cte_name}' column count mismatch: {} != {}",
            base_schema.fields.len(),
            recursive_schema.fields.len()
        )));
    }

    for (index, (base_field, recursive_field)) in base_schema
        .fields
        .iter()
        .zip(recursive_schema.fields.iter())
        .enumerate()
    {
        if !recursive_types_compatible(&base_field.data_type, &recursive_field.data_type) {
            return Err(CassieError::Planner(format!(
                "recursive CTE '{cte_name}' column {} has incompatible types: {} != {}",
                index + 1,
                base_field.data_type.type_name(),
                recursive_field.data_type.type_name()
            )));
        }
    }
    Ok(())
}

fn recursive_types_compatible(base: &DataType, recursive: &DataType) -> bool {
    if matches!(base, DataType::Null) || matches!(recursive, DataType::Null) {
        return true;
    }
    match (base, recursive) {
        (
            DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float,
            DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float,
        )
        | (
            DataType::Text | DataType::Char { .. } | DataType::Varchar { .. },
            DataType::Text | DataType::Char { .. } | DataType::Varchar { .. },
        ) => true,
        (DataType::Array(base), DataType::Array(recursive)) => {
            recursive_types_compatible(base, recursive)
        }
        _ => base == recursive,
    }
}

pub(super) fn cte_output_fields(cte_query: &CteQuery) -> Result<Vec<String>, CassieError> {
    let query = match cte_query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };

    let Some(select) = super::cte_bodies::select_view(query) else {
        return Err(CassieError::Planner(
            "CTE body must be a SELECT statement".into(),
        ));
    };
    if select.projection.iter().any(matches_wildcard) {
        return Ok(vec!["*".into()]);
    }

    Ok(projected_column_names(&select.projection))
}

pub(super) fn projected_column_names(projection: &[SelectItem]) -> Vec<String> {
    let label = |function: &str| {
        cassie_sql::output_label::function_label(function).unwrap_or_else(|| function.to_owned())
    };
    projection
        .iter()
        .map(|item| match item {
            SelectItem::Function {
                function,
                alias: None,
            } => label(&function.name),
            SelectItem::WindowFunction {
                function,
                alias: None,
            } => label(&function.name),
            item => item.output_name(),
        })
        .collect()
}

pub(super) fn matches_wildcard(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Wildcard)
        || matches!(item, SelectItem::Column { name, .. } if crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name))
}

/// Preceding FROM items share one namespace. Enclosing SELECTs are searched
/// only for names that namespace does not supply.
#[derive(Clone, Copy)]
struct LateralScope<'a> {
    enclosing: &'a HashSet<String>,
    preceding: &'a HashSet<String>,
}

impl<'a> LateralScope<'a> {
    fn visible(self) -> Cow<'a, HashSet<String>> {
        if self.preceding.is_empty() {
            Cow::Borrowed(self.enclosing)
        } else if self.enclosing.is_empty() {
            Cow::Borrowed(self.preceding)
        } else {
            Cow::Owned(super::references::fields_with_outer_scope(
                self.preceding.clone(),
                self.enclosing,
            ))
        }
    }
}

/// Binds the relation that a `TABLESAMPLE` reads, and its arguments. Those
/// name no column of that relation, only ones of the rows around it.
fn bind_table_sample(
    source: QuerySource,
    (method, rate, repeatable): (TableSampleMethod, Expr, Option<Expr>),
    (catalog, scope, context): (&Catalog, &CteScope<'_>, &BindingContext),
    lateral_scope: LateralScope<'_>,
) -> Result<QuerySource, CassieError> {
    let visible = lateral_scope.visible();
    let references = super::references::ReferenceScope::new(scope, catalog, context);
    for argument in std::iter::once(&rate).chain(&repeatable) {
        validate_expression_in_scope(argument, &visible, &HashSet::new(), false, references)?;
    }
    let source =
        bind_query_source_with_lateral_fields(source, catalog, scope, lateral_scope, context)?;
    require_sampled_table(&source, catalog)?;
    Ok(QuerySource::TableSample {
        source: Box::new(source),
        method,
        rate,
        repeatable,
    })
}

/// A table or a materialized view holds rows to sample. A view or a `WITH`
/// query does not.
fn require_sampled_table(source: &QuerySource, catalog: &Catalog) -> Result<(), CassieError> {
    match source {
        QuerySource::Aliased { source, .. } => require_sampled_table(source, catalog),
        QuerySource::Collection(name) if catalog.get_view(name).is_none() => Ok(()),
        _ => Err(cassie_runtime::DiagnosticError::new(
            "0A000",
            "TABLESAMPLE clause can only be applied to tables and materialized views",
        )
        .into()),
    }
}

fn bind_query_source_with_lateral_fields(
    source: QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_scope: LateralScope<'_>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    match source {
        QuerySource::Values { rows } => {
            bind_values_source(rows, catalog, scope, lateral_scope.enclosing, context)
        }

        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            let starred = super::column_list::starred(&source);
            if starred && !column_aliases.is_empty() && !context.older_definitions.is_empty() {
                // Lowering the subquery expands its star before the outer
                // column list can see the original hidden field.
                if super::aliases::source_identity_positions(&source, catalog, scope)
                    .is_ok_and(|positions| !positions.is_empty())
                {
                    super::stored_definitions::refuse_hidden_list(context)?;
                }
            }
            let source = bind_query_source_with_lateral_fields(
                *source,
                catalog,
                scope,
                lateral_scope,
                context,
            )?;
            let (source, column_aliases) = super::column_list::bind(
                source,
                &alias,
                column_aliases,
                starred,
                catalog,
                (scope, context),
            )?;
            super::aliases::columns(&source, &column_aliases, catalog, scope)?;
            Ok(QuerySource::Aliased {
                source: Box::new(source),
                alias,
                column_aliases,
            })
        }
        QuerySource::TableSample {
            source,
            method,
            rate,
            repeatable,
        } => bind_table_sample(
            *source,
            (method, rate, repeatable),
            (catalog, scope, context),
            lateral_scope,
        ),
        QuerySource::Collection(name) => bind_collection_source(&name, catalog, scope, context),
        QuerySource::Cte(name) => Ok(QuerySource::Cte(name)),
        QuerySource::SingleRow => Ok(QuerySource::SingleRow),
        source @ QuerySource::TableFunction { .. } => {
            bind_table_function(source, catalog, &lateral_scope.visible(), context)
        }
        QuerySource::Subquery {
            alias,
            select,
            lateral,
        } => {
            let visible_lateral_fields = if lateral {
                lateral_scope.visible()
            } else {
                Cow::Borrowed(lateral_scope.enclosing)
            };
            let mut select = bind_select_with_lateral_fields(
                *select,
                catalog,
                scope,
                &visible_lateral_fields,
                context,
            )?;
            super::output_names::name_function_columns(&mut select.projection);
            // The enclosing query types its own expressions from this output.
            super::subquery_types::annotate_source(&mut select, scope, catalog, context);
            Ok(QuerySource::Subquery {
                alias,
                select: Box::new(select),
                lateral,
            })
        }
        join @ QuerySource::Join { .. } => {
            bind_join_source_with_lateral_fields(join, catalog, scope, lateral_scope, context)
        }
    }
}

fn bind_values_source(
    mut rows: Vec<Vec<Expr>>,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    enclosing: &HashSet<String>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    // A carried column still needs an outer row at execution. Without that row
    // the standalone subquery plan must be retried per row.
    for expression in rows.iter().flatten() {
        if expression.any_descendant_or_self(&mut |node| {
            matches!(node, Expr::Cast { identity: crate::sql::ast::CastIdentity::Carried, expr, .. }
                if matches!(expr.as_ref(), Expr::Column(_)))
        }) {
            super::references::validate_expression(expression, enclosing, &HashSet::new(), false)?;
        }
    }
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    super::values::coerce_with_controls(&mut rows, &user_functions, &[], scope.controls())?;
    Ok(QuerySource::Values { rows })
}

fn bind_join_source_with_lateral_fields(
    source: QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_scope: LateralScope<'_>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    let QuerySource::Join {
        left,
        right,
        kind,
        on,
        using,
    } = source
    else {
        unreachable!("join source helper receives only joins")
    };
    let left =
        bind_query_source_with_lateral_fields(*left, catalog, scope, lateral_scope, context)?;
    let preceding = join_fields(
        lateral_scope.preceding.clone(),
        source_fields(catalog, &left, scope)?,
    );
    let mut right = *right;
    super::aliases::join_using::lower_lateral(&left, &mut right, catalog, scope, context)?;
    super::aliases::lower_lateral(&left, &mut right, catalog, scope)?;
    let unbound_right = matches!(kind, JoinKind::Right | JoinKind::Full).then(|| right.clone());
    let right = bind_query_source_with_lateral_fields(
        right,
        catalog,
        scope,
        LateralScope {
            preceding: &preceding,
            ..lateral_scope
        },
        context,
    )?;
    if let Some(unbound_right) = unbound_right {
        reject_left_reads_on_preserved_side(
            &unbound_right,
            catalog,
            scope,
            lateral_scope,
            context,
        )?;
    }
    let mut joined = QuerySource::Join {
        left: Box::new(left),
        right: Box::new(right),
        kind,
        on,
        using,
    };
    super::aliases::join_using::lower_join(&mut joined, catalog, scope, context)?;
    super::aliases::lower_join_on(&mut joined, catalog, scope, lateral_scope.enclosing)?;
    let enclosing = lateral_scope.enclosing;
    super::aliases::join_using::lower_join_condition(&mut joined, catalog, scope, enclosing)?;
    validate_join_source(
        &mut joined,
        catalog,
        scope,
        lateral_scope.enclosing,
        context,
    )?;
    Ok(joined)
}

/// The right side of a RIGHT or FULL join is the preserved side, so PostgreSQL forbids it to read
/// the left side even when it is LATERAL. It binds against the enclosing scope alone: a reference
/// that only the left side supplies is reported as an invalid FROM-clause reference.
fn reject_left_reads_on_preserved_side(
    right: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_scope: LateralScope<'_>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let probe = bind_query_source_with_lateral_fields(
        right.clone(),
        catalog,
        scope,
        lateral_scope,
        context,
    );
    match probe {
        Err(CassieError::UndefinedColumn(_)) => Err(cassie_runtime::DiagnosticError::new(
            "42P01",
            "invalid reference to FROM-clause entry for the left side of a RIGHT or FULL JOIN",
        )
        .with_detail("The combining JOIN type must be INNER or LEFT for a LATERAL reference.")
        .into()),
        _ => Ok(()),
    }
}

fn validate_join_source(
    joined: &mut QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    enclosing: &HashSet<String>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    // A comma or `CROSS JOIN` has no condition to resolve. The query that reads
    // the join resolves the names and types of its relations once.
    if matches!(
        joined,
        QuerySource::Join {
            on: Expr::BoolLiteral(true),
            ..
        }
    ) {
        return Ok(());
    }
    let known_fields = super::references::fields_with_outer_scope(
        source_fields(catalog, joined, scope)?,
        enclosing,
    );
    if let QuerySource::Join { on, .. } = joined {
        validate_expression_in_scope(
            on,
            &known_fields,
            &HashSet::new(),
            false,
            super::references::ReferenceScope::new(scope, catalog, context),
        )?;
    }
    let mut field_types = crate::sql::source_field_type_map(joined, catalog);
    super::cte_field_types::add(joined, scope, &mut field_types);
    let types =
        super::coalesce_results::ResultTypes::for_cte_scope(joined, &[], catalog, context, scope)?;
    if let QuerySource::Join { on, .. } = joined {
        // A join predicate is bound before the SELECT's other expressions.
        // Resolve the common CASE type before arithmetic chooses its operator.
        if on.any_descendant_or_self(&mut |node| matches!(node, Expr::Case { .. })) {
            *on = super::case_unify::unify_case_results(on, &|expr| types.expression_type(expr));
        }
        super::boolean_contexts::validate_predicate(on, &types, "JOIN ON", catalog, context)?;
        validate_expression_operand_families(on, &field_types)?;
        super::json_predicates::rewrite(on, &field_types);
    }
    Ok(())
}

pub(super) fn source_fields(
    catalog: &Catalog,
    source: &QuerySource,
    scope: &CteScope<'_>,
) -> Result<HashSet<String>, CassieError> {
    match source {
        QuerySource::Values { rows } => Ok(super::values::names(rows).collect()),

        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            // Named VALUES columns are also available on captured outer rows.
            // Generated table functions still use their physical output slots.
            let named_values =
                matches!(source.as_ref(), QuerySource::Values { .. }) && !column_aliases.is_empty();
            let column_names = if named_values {
                column_aliases.as_slice()
            } else {
                &[]
            };
            let names = super::aliases::columns(source, column_names, catalog, scope)?;
            let qualifier = cassie_binder::aliases::qualifier(alias);
            // Alias columns already contain canonical SQL field keys. Do not
            // quote those keys again as literal catalog field spellings.
            let mut fields = HashSet::new();
            for (visible, physical) in names {
                if named_values && visible != physical {
                    fields.insert(format!("{qualifier}.{visible}"));
                    fields.insert(visible);
                }
                fields.insert(format!("{qualifier}.{physical}"));
                fields.insert(physical);
            }
            if matches!(source.as_ref(), QuerySource::Collection(_)) {
                fields.extend(qualified_fields(
                    &qualifier,
                    [ROW_IDENTITY_COLUMN.to_string()],
                ));
            }
            fields.extend(qualified_fields(
                &qualifier,
                crate::catalog::virtual_tableoid::source_field(source).map(|field| field.name),
            ));
            Ok(fields)
        }
        QuerySource::TableSample { source, .. } => source_fields(catalog, source, scope),
        QuerySource::Collection(name) => {
            if let Some(fields) = virtual_views::schema(name) {
                let system_field = crate::catalog::virtual_tableoid::source_field(source);
                Ok(qualified_fields(
                    name,
                    fields
                        .into_iter()
                        .map(|(field, _)| field)
                        .chain(system_field.map(|field| field.name)),
                ))
            } else if let Some(projection) = catalog.get_materialized_projection(name) {
                let materialized = projection.materialized.ok_or_else(|| {
                    CassieError::Planner(format!(
                        "materialized projection '{name}' is missing output schema"
                    ))
                })?;
                Ok(qualified_fields(
                    name,
                    materialized
                        .output_schema
                        .fields
                        .into_iter()
                        .map(|field| field.name),
                ))
            } else {
                let schema = catalog
                    .get_schema(name)
                    .ok_or_else(|| CassieError::CollectionNotFound(name.to_string()))?;
                Ok(base_table_fields(name, &schema))
            }
        }
        QuerySource::Cte(name) => scope
            .get(name)
            .map(|binding| cte_columns::source_fields(name, binding))
            .ok_or_else(|| CassieError::CollectionNotFound(name.clone())),
        QuerySource::SingleRow => Ok(HashSet::new()),
        QuerySource::TableFunction { name, .. } => Ok(qualified_fields(
            name,
            table_function_columns(source)
                .into_iter()
                .map(|(name, _)| name),
        )),
        QuerySource::Subquery { alias, select, .. } => {
            Ok(cte_columns::derived_fields(alias, select, catalog, scope))
        }
        QuerySource::Join { left, right, .. } => Ok(join_fields(
            source_fields(catalog, left, scope)?,
            source_fields(catalog, right, scope)?,
        )),
    }
}

fn join_fields(mut fields: HashSet<String>, right_fields: HashSet<String>) -> HashSet<String> {
    if fields.is_empty() {
        return right_fields;
    }
    // Both sides of a join resolve the internal identity the same way
    // (see `planner::logical::reserved_id`), so `_id`, and a bare `id`
    // that means the identity on either side, are never ambiguous.
    let id_is_identity =
        fields.contains(IDENTITY_ALIAS_MARKER) || right_fields.contains(IDENTITY_ALIAS_MARKER);
    let ambiguous = fields
        .intersection(&right_fields)
        .filter(|field| {
            !field.starts_with("__cassie_ambiguous__.")
                && crate::sql::ColumnIdentifierPath::parse(field)
                    .is_ok_and(|column| !column.is_qualified())
        })
        .filter(|field| {
            !(is_row_identity_column(field) || (id_is_identity && is_legacy_id_column(field)))
        })
        .cloned()
        .collect::<Vec<_>>();
    for field in ambiguous {
        fields.insert(format!("__cassie_ambiguous__.{field}"));
    }
    fields.extend(right_fields);
    fields
}

/// Marks a field set whose bare `id` is the internal-identity alias rather
/// than a declared column. Never a valid user identifier.
pub(super) const IDENTITY_ALIAS_MARKER: &str = "__cassie_identity__.id";

/// The names a base table exposes: its declared fields, the reserved `_id`
/// row identity, and, only when the table declares no `id` of its own, the
/// legacy bare `id` alias for that identity. Derived relations never get
/// these implicitly; they expose only what they project.
pub(super) fn base_table_fields(
    qualifier: &str,
    schema: &cassie_catalog::CollectionSchema,
) -> HashSet<String> {
    let mut names = schema
        .fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    names.push(ROW_IDENTITY_COLUMN.to_string());
    let alias_is_identity = !schema.declares_id();
    if alias_is_identity {
        names.push(LEGACY_ID_COLUMN.to_string());
    }
    let mut fields = qualified_fields(qualifier, names);
    if alias_is_identity {
        fields.insert(IDENTITY_ALIAS_MARKER.to_string());
    }
    fields
}

/// Refuses to read a `WITH` query that writes without `RETURNING`.
fn require_returning(name: &str, binding: &super::CteBinding) -> Result<(), CassieError> {
    if binding
        .row_fields
        .iter()
        .any(|field| field.name == crate::sql::ast::NO_RETURNING_COLUMN)
    {
        return Err(CassieError::Unsupported(format!(
            "WITH query \"{name}\" does not have a RETURNING clause"
        )));
    }
    Ok(())
}

fn bind_collection_source(
    name: &IdentifierPath,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<QuerySource, CassieError> {
    if let Some(local) = crate::sql::cte_identity::reference_name(name) {
        if let Some(binding) = scope.get(local) {
            require_returning(local, binding)?;
            return Ok(QuerySource::Cte(local.to_owned()));
        }
    }
    let resolved = match resolve_relation_path(name, catalog, context) {
        Ok(resolved) => resolved,
        Err(error) => {
            return super::sequence_relations::source_or(error, name, catalog, scope, context)
        }
    };
    if let Some(view) = catalog.get_view(&resolved) {
        super::stored_definitions::check_view(&view, catalog, context)?;
    }
    Ok(QuerySource::Collection(
        IdentifierPath::parse(&resolved).map_err(CassieError::Planner)?,
    ))
}
