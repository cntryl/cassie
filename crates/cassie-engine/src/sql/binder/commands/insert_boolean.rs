//! Destination Boolean context for INSERT VALUES and SELECT projections.

use super::super::{boolean_contexts, coalesce_results::ResultTypes, temporal_arrays};
use super::{
    BindingContext, Catalog, CollectionSchema, DataType, Expr, HashMap, InsertSource, SelectItem,
};
use crate::sql::ast::{
    CastIdentity, CommonTableExpression, InsertStatement, OrderPosition, QuerySource,
    SelectStatement,
};
use crate::types::{FieldSchema, Schema};
use cassie_runtime::CassieError;

pub(super) fn validate(
    statement: &mut InsertStatement,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    validate_with_domains(statement, schema, catalog, context, &[], false)
}

pub(super) fn validate_with_parameters(
    statement: &mut InsertStatement,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    validate_with_domains(statement, schema, catalog, context, parameter_types, true)
}

fn validate_with_domains(
    statement: &mut InsertStatement,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
    resolved_domains: bool,
) -> Result<(), CassieError> {
    match &mut statement.source {
        InsertSource::Values(rows) => validate_values(
            rows,
            &statement.columns,
            &statement.array_targets,
            schema,
            catalog,
            context,
            parameter_types,
        ),
        InsertSource::Select(select) => {
            validate_select(
                select,
                &statement.columns,
                &statement.array_targets,
                schema,
                catalog,
                context,
                &SelectScope {
                    schemas: &HashMap::new(),
                    ctes: &[],
                    parameter_types,
                    resolved_domains,
                },
            )?;
            assign_number_literals(select, &statement.columns, &statement.array_targets, schema);
            Ok(())
        }
    }
}

/// A quoted constant that a plain `SELECT` of `INSERT` selects for a number
/// column is a number, as in `INSERT ... VALUES`. `PostgreSQL` reads it as
/// text in a set operation, with `DISTINCT`, and where `ORDER BY` or `GROUP BY`
/// names it.
fn assign_number_literals(
    select: &mut SelectStatement,
    columns: &[String],
    targets: &[crate::sql::ast::UpdateTarget],
    schema: &CollectionSchema,
) {
    if select.set.is_some() || select.distinct || !select.distinct_on.is_empty() {
        return;
    }
    let (order, groups) = (&select.order, &select.group_by);
    let items = select
        .projection
        .iter_mut()
        .take_while(|item| !matches!(item, SelectItem::Wildcard));
    for (index, item) in items.enumerate() {
        let SelectItem::Expr { expr, alias } = item else {
            continue;
        };
        let Expr::StringLiteral(text) = &*expr else {
            continue;
        };
        // A position in ORDER BY or GROUP BY has become the constant it counts to.
        let is_constant = |key: &Expr| matches!(key, Expr::StringLiteral(key) if key == text);
        let is_sorted = order.iter().any(|key| {
            key.position.and_then(OrderPosition::index) == Some(index)
                || is_constant(&key.expr)
                || matches!(&key.expr, Expr::Column(name)
                    if alias.as_deref().is_some_and(|alias| name.eq_ignore_ascii_case(alias)))
        }) || groups.iter().any(is_constant);
        let number = expected_type(index, columns, targets, schema)
            .map(DataType::flattened)
            .filter(|data_type| {
                matches!(
                    data_type,
                    DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
                )
            });
        let Some(number) = number.filter(|_| !is_sorted) else {
            continue;
        };
        *expr = Expr::Cast {
            expr: Box::new(std::mem::replace(expr, Expr::Null)),
            data_type: number.clone(),
            source_type: None,
            identity: CastIdentity::Scalar,
        };
    }
}

struct SelectScope<'a> {
    schemas: &'a HashMap<String, Schema>,
    ctes: &'a [CommonTableExpression],
    parameter_types: &'a [i32],
    resolved_domains: bool,
}

fn expected_type<'a>(
    index: usize,
    columns: &[String],
    array_targets: &[crate::sql::ast::UpdateTarget],
    schema: &'a CollectionSchema,
) -> Option<&'a DataType> {
    let field_type = (if columns.is_empty() {
        schema.fields.get(index)
    } else {
        columns
            .get(index)
            .and_then(|name| schema.fields.iter().find(|field| field.name == *name))
    }
    .map(|field| &field.data_type))?;
    array_targets
        .iter()
        .find(|target| target.assignment_index == index)
        .and_then(|target| match field_type {
            DataType::Array(element)
                if target.subscripts.iter().all(|subscript| {
                    matches!(subscript, crate::sql::ast::ArraySubscript::Index(_))
                }) =>
            {
                Some(element.as_ref())
            }
            _ => None,
        })
        .or(Some(field_type))
}

/// Whether `width` values fit the target: without a column list they fill the
/// first columns.
fn fits(width: usize, columns: &[String], schema: &CollectionSchema) -> bool {
    if columns.is_empty() {
        width <= schema.fields.len()
    } else {
        width == columns.len()
    }
}

fn validate_values(
    rows: &mut [Vec<Expr>],
    columns: &[String],
    array_targets: &[crate::sql::ast::UpdateTarget],
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    validate_insert_array_targets(array_targets, columns, schema)?;
    if rows.iter().any(|row| !fits(row.len(), columns, schema)) {
        // The existing executor owns INSERT shape errors.
        return Ok(());
    }
    let types = ResultTypes::for_source_with_parameters(
        &QuerySource::SingleRow,
        &[],
        catalog,
        context,
        parameter_types,
    )?;
    for row in rows {
        for (index, expression) in row.iter_mut().enumerate() {
            if expression.is_default_assignment() {
                continue;
            }
            boolean_contexts::validate_value(
                expression,
                &types,
                expected_type(index, columns, array_targets, schema),
                catalog,
                context,
            )?;
        }
    }
    validate_array_subscripts(array_targets, &types, catalog, context)?;
    Ok(())
}

fn validate_select(
    select: &mut SelectStatement,
    columns: &[String],
    array_targets: &[crate::sql::ast::UpdateTarget],
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
    scope: &SelectScope<'_>,
) -> Result<(), CassieError> {
    validate_insert_array_targets(array_targets, columns, schema)?;
    // Preserve the existing qualified-wildcard restriction and runtime error.
    if select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Column { name, .. } if name.ends_with('*')))
    {
        return Ok(());
    }
    let types = ResultTypes::for_scope_with_parameters(
        &select.source,
        &select.ctes,
        catalog,
        context,
        scope.schemas,
        scope.parameter_types,
    )?
    .with_resolved_coalesce_domains(scope.resolved_domains);
    let ctes: Vec<_> = scope.ctes.iter().chain(&select.ctes).cloned().collect();
    let wildcard = wildcard_fields(select, &ctes, catalog, context, scope.parameter_types)?;
    let width: usize = select
        .projection
        .iter()
        .map(|item| {
            if matches!(item, SelectItem::Wildcard) {
                wildcard.len()
            } else {
                1
            }
        })
        .sum();
    if !fits(width, columns, schema) {
        // Do not change shape-error phase or coerce an invalid INSERT shape.
        return Ok(());
    }
    boolean_contexts::validate_select_with_types(select, &types, catalog, context)?;
    let targets = (0..width)
        .map(|index| expected_type(index, columns, array_targets, schema))
        .collect::<Vec<_>>();
    temporal_arrays::wildcard(&mut select.projection, &select.source, &wildcard, &targets);
    let mut index = 0;
    for item in &mut select.projection {
        if matches!(item, SelectItem::Wildcard) {
            for field in &wildcard {
                validate_known_type(
                    &field.data_type,
                    &types,
                    expected_type(index, columns, array_targets, schema),
                    catalog,
                    context,
                )?;
                index += 1;
            }
        } else {
            validate_item(
                item,
                &types,
                expected_type(index, columns, array_targets, schema),
                catalog,
                context,
            )?;
            index += 1;
        }
    }
    if let Some(set) = &mut select.set {
        validate_select(
            &mut set.right,
            columns,
            array_targets,
            schema,
            catalog,
            context,
            &SelectScope {
                schemas: types.cte_schemas(),
                ctes: &ctes,
                parameter_types: scope.parameter_types,
                resolved_domains: scope.resolved_domains,
            },
        )?;
    }
    validate_array_subscripts(array_targets, &types, catalog, context)?;
    Ok(())
}

fn validate_insert_array_targets(
    targets: &[crate::sql::ast::UpdateTarget],
    columns: &[String],
    schema: &CollectionSchema,
) -> Result<(), CassieError> {
    for target in targets {
        let field = if columns.is_empty() {
            schema.fields.get(target.assignment_index)
        } else {
            columns
                .get(target.assignment_index)
                .and_then(|column| schema.fields.iter().find(|field| field.name == *column))
        };
        if !field.is_some_and(|field| matches!(field.data_type, DataType::Array(_))) {
            return Err(cassie_runtime::DiagnosticError::new(
                "42804",
                "INSERT array target is not an array".to_string(),
            )
            .into());
        }
        if target.subscripts.len() != 1
            || !matches!(
                target.subscripts.first(),
                Some(crate::sql::ast::ArraySubscript::Index(_))
            )
        {
            return Err(CassieError::Unsupported(
                "INSERT array targets currently support one element index".into(),
            ));
        }
    }
    Ok(())
}

fn validate_array_subscripts(
    targets: &[crate::sql::ast::UpdateTarget],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for target in targets {
        if target.subscripts.len() != 1
            || !matches!(
                target.subscripts.first(),
                Some(crate::sql::ast::ArraySubscript::Index(_))
            )
        {
            return Err(CassieError::Unsupported(
                "INSERT array targets currently support one element index".into(),
            ));
        }
        for subscript in &target.subscripts {
            match subscript {
                crate::sql::ast::ArraySubscript::Index(index) => {
                    let mut index = index.clone();
                    boolean_contexts::validate_value(
                        &mut index,
                        types,
                        Some(&DataType::Int),
                        catalog,
                        context,
                    )?;
                }
                crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                    for bound in lower.iter().chain(upper) {
                        let mut bound = bound.clone();
                        boolean_contexts::validate_value(
                            &mut bound,
                            types,
                            Some(&DataType::Int),
                            catalog,
                            context,
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// The columns that `*` selects, when the projection has one.
fn wildcard_fields(
    select: &SelectStatement,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<Vec<FieldSchema>, CassieError> {
    if !select
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return Ok(Vec::new());
    }
    let functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    super::super::wildcard::wildcard_output_fields_with_parameters(
        &select.source,
        ctes,
        catalog,
        &functions,
        parameter_types,
    )
}

fn validate_item(
    item: &mut SelectItem,
    types: &ResultTypes,
    expected: Option<&DataType>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    // Window output types come from the same inferred projected schema as
    // Describe; their arguments were already validated while binding SELECT.
    let window_type = matches!(item, SelectItem::WindowFunction { .. })
        .then(|| types.projection_type(item))
        .flatten();
    match item {
        SelectItem::Expr { expr, .. } => {
            boolean_contexts::validate_selected_value(expr, types, expected, catalog, context)
        }
        SelectItem::Column { name, .. } => boolean_contexts::validate_selected_value(
            &mut Expr::Column(name.clone()),
            types,
            expected,
            catalog,
            context,
        ),
        SelectItem::Function { function, .. } => boolean_contexts::validate_selected_value(
            &mut Expr::Function(Box::new(function.clone())),
            types,
            expected,
            catalog,
            context,
        ),
        SelectItem::WindowFunction { .. } => match window_type {
            Some(data_type) => validate_known_type(&data_type, types, expected, catalog, context),
            None => Ok(()),
        },
        SelectItem::Wildcard => Ok(()),
    }?;
    if let Some(expected) = expected {
        temporal_arrays::selected(item, types, expected);
    }
    Ok(())
}

fn validate_known_type(
    data_type: &DataType,
    types: &ResultTypes,
    expected: Option<&DataType>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    // This temporary expression carries resolved output metadata only. It is
    // never retained in the SQL AST or executed, and is not unknown input.
    let mut expression = Expr::Cast {
        expr: Box::new(Expr::Null),
        data_type: data_type.clone(),
        source_type: None,
        identity: crate::sql::ast::CastIdentity::Scalar,
    };
    boolean_contexts::validate_selected_value(&mut expression, types, expected, catalog, context)
}
