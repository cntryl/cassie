#[path = "inference_expressions.rs"]
mod expressions;
#[doc(hidden)]
pub use expressions::VECTOR_PARAMETER_TYPE_OID;
pub(crate) use expressions::{
    data_type_for_parameter_oid, infer_expr_type, integer_literal_type, known_expr_type,
};

#[path = "inference_projection.rs"]
mod projection;
#[path = "inference_types.rs"]
mod types;
use projection::projection_schema;
#[path = "inference_set.rs"]
mod set;
pub(super) use set::{common_set_numeric_type, resolve_set_types, resolved_set_type};

use super::{
    virtual_views, BinaryOp, Catalog, CommonTableExpression, CteQuery, DataType, Expr, FieldSchema,
    FunctionCall, HashMap, QuerySource, Schema, SelectItem, SelectStatement,
};
use cassie_runtime::CassieError;

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn infer_select_schema(
    select: &SelectStatement,
    catalog: &Catalog,
) -> Result<Schema, CassieError> {
    infer_select_schema_with_ctes(select, catalog, &HashMap::new())
}

pub(super) fn infer_select_schema_with_ctes(
    select: &SelectStatement,
    catalog: &Catalog,
    ctes: &HashMap<String, Schema>,
) -> Result<Schema, CassieError> {
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        "postgres",
        &[crate::catalog::DEFAULT_SCHEMA.to_string()],
        false,
    );

    infer_select_schema_with_scope(select, catalog, ctes, &user_functions)
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn infer_select_schema_with_context(
    select: &SelectStatement,
    catalog: &Catalog,
    context: &super::BindingContext,
) -> Result<Schema, CassieError> {
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );

    infer_select_schema_with_scope(select, catalog, &HashMap::new(), &user_functions)
}

pub(super) fn infer_select_schema_with_scope(
    select: &SelectStatement,
    catalog: &Catalog,
    outer_ctes: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Schema, CassieError> {
    infer_select_schema_with_parameters(select, catalog, outer_ctes, user_functions, &[])
}

pub(super) fn infer_select_schema_with_parameters(
    select: &SelectStatement,
    catalog: &Catalog,
    outer_ctes: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Schema, CassieError> {
    infer_select_schema_with_outer(
        select,
        catalog,
        outer_ctes,
        user_functions,
        parameter_types,
        None,
    )
}

pub(super) fn infer_select_schema_with_outer(
    select: &SelectStatement,
    catalog: &Catalog,
    outer_ctes: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Schema, CassieError> {
    select_schema(
        select,
        catalog,
        outer_ctes,
        user_functions,
        parameter_types,
        outer_fields,
        ProjectionMode::Output,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProjectionMode {
    Output,
    SetOperand,
}

impl ProjectionMode {
    fn unresolved(self) -> DataType {
        match self {
            Self::Output => DataType::Text,
            Self::SetOperand => DataType::Null,
        }
    }
}

#[path = "inference_source.rs"]
mod source;
pub(in crate::sql::binder) use source::{
    append_source_qualifiers, infer_select_source_fields, infer_source_schema_with_outer,
    infer_source_schema_with_parameters, infer_source_schemas, SourceField, SourceSchemas,
    HIDDEN_SOURCE_IDENTITY,
};

pub(super) fn infer_source_output(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Schema, CassieError> {
    source::infer_source_schemas(
        source,
        catalog,
        cte_schemas,
        user_functions,
        false,
        parameter_types,
        outer_fields,
    )
    .map(|schemas| schemas.output)
}

pub(super) fn select_schema(
    select: &SelectStatement,
    catalog: &Catalog,
    outer_ctes: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
    mode: ProjectionMode,
) -> Result<Schema, CassieError> {
    let mut cte_schemas = outer_ctes.clone();
    for cte in &select.ctes {
        let schema = infer_cte_schema_with_parameters(
            cte,
            catalog,
            &cte_schemas,
            user_functions,
            parameter_types,
        )?;
        cte_schemas.insert(cte.name.clone(), schema);
    }

    let source = source::infer_source_schemas(
        &select.source,
        catalog,
        &cte_schemas,
        user_functions,
        false,
        parameter_types,
        outer_fields,
    )?;
    let mut lookup = source.lookup;
    append_source_qualifiers(&select.source, catalog, &cte_schemas, &mut lookup)?;
    if let Some(outer) = outer_fields {
        // The inner source owns unqualified names; explicit outer names remain
        // available only in this inference lookup, never in wildcard output.
        lookup.fields.extend(outer.fields.iter().cloned());
    }
    let cte_scope = cte_schemas
        .iter()
        .map(|(name, schema)| {
            let row_fields = schema.fields.clone();
            let visible = row_fields.iter().map(|field| field.name.clone()).collect();
            (
                name.clone(),
                super::CteBinding {
                    visible,
                    row_fields,
                    identities: Vec::new(),
                },
            )
        })
        .collect();
    let wildcard_context = QualifiedWildcardContext {
        source: &select.source,
        catalog,
        cte_scope: &cte_scope,
        ctes: &select.ctes,
        outer_ctes,
        lookup: &lookup,
    };
    let mut fields = infer_select_projection_schema(
        &select.projection,
        &source.output,
        user_functions,
        parameter_types,
        &wildcard_context,
        mode,
    )?;

    if let Some(set) = &select.set {
        let right_schema = select_schema(
            &set.right,
            catalog,
            &cte_schemas,
            user_functions,
            parameter_types,
            outer_fields,
            mode,
        )?;
        if fields.fields.len() != right_schema.fields.len() {
            return Err(CassieError::Planner(format!(
                "set operation column count mismatch: {} != {}",
                fields.fields.len(),
                right_schema.fields.len()
            )));
        }
        resolve_set_types(&mut fields.fields, &right_schema.fields);
    }

    fields.fields.iter_mut().for_each(|field| {
        field.nullable = true;
    });

    Ok(fields)
}

/// Resolves the output schema of the CTE named `name`, as a collection schema
/// for result metadata.
///
/// A CTE is not a catalog object, so `Catalog::get_schema` finds nothing for it
/// and result metadata used to fall back to `text` for every column. Earlier
/// CTEs are resolved first because a later one may select from them.
///
/// # Errors
///
/// Returns `None` when no CTE of that name is in scope, or when its body
/// cannot be inferred; callers then keep their existing fallback.
#[must_use]
pub fn cte_collection_schema(
    ctes: &[CommonTableExpression],
    name: &str,
    catalog: &Catalog,
) -> Option<cassie_catalog::CollectionSchema> {
    let functions = catalog.list_functions();
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &functions,
        "postgres",
        &[crate::catalog::DEFAULT_SCHEMA.to_string()],
        false,
    );

    cte_collection_schema_with_functions(ctes, name, catalog, &user_functions)
}

/// Infers a CTE-backed collection schema with the caller's visible functions.
#[must_use]
pub(crate) fn cte_collection_schema_with_functions(
    ctes: &[CommonTableExpression],
    name: &str,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Option<cassie_catalog::CollectionSchema> {
    let mut in_scope: HashMap<String, Schema> = HashMap::new();
    for cte in ctes {
        let schema = infer_cte_schema(cte, catalog, &in_scope, user_functions).ok()?;
        let cte_name = cte.name.clone();
        if cte_name == name {
            return Some(cassie_catalog::CollectionSchema {
                collection: name.to_string(),
                fields: schema
                    .fields
                    .into_iter()
                    .map(|field| cassie_catalog::FieldMeta {
                        name: field.name,
                        data_type: field.data_type,
                        domain: None,
                        is_indexed: false,
                        boost: None,
                    })
                    .collect(),
            });
        }
        in_scope.insert(cte_name, schema);
    }
    None
}

pub(super) fn infer_cte_schema(
    cte: &CommonTableExpression,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Schema, CassieError> {
    infer_cte_schema_with_parameters(cte, catalog, cte_schemas, user_functions, &[])
}

pub(super) fn infer_cte_schema_with_parameters(
    cte: &CommonTableExpression,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Schema, CassieError> {
    let query = match &cte.query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };

    let Some(select) = super::cte_bodies::select_view(query) else {
        return Err(CassieError::Planner(
            "CTE body must be a SELECT statement".into(),
        ));
    };

    let mut schema = infer_select_schema_with_parameters(
        &select,
        catalog,
        cte_schemas,
        user_functions,
        parameter_types,
    )?;

    let recursive = matches!(cte.query, CteQuery::Recursive { .. });
    let placeholder = cte.aliases.len() == 1 && cte.aliases[0] == "*";
    if !cte.aliases.is_empty() && !placeholder {
        if cte.aliases.len() > schema.fields.len()
            || (recursive && schema.fields.len() != cte.aliases.len())
        {
            return Err(CassieError::Planner(format!(
                "CTE '{}' alias count does not match output columns",
                cte.name
            )));
        }

        for (field, alias) in schema.fields.iter_mut().zip(cte.aliases.iter()) {
            field.name.clone_from(alias);
        }
    }

    Ok(schema)
}

/// The output of a catalog view, whose columns are `columns`.
fn view_schema(columns: Vec<(String, DataType)>) -> Schema {
    Schema {
        fields: columns
            .into_iter()
            .map(|(name, data_type)| FieldSchema {
                name,
                data_type,
                nullable: true,
            })
            .collect(),
    }
}

pub(super) fn relation_output_schema(catalog: &Catalog, name: &str) -> Result<Schema, CassieError> {
    if let Some(fields) = virtual_views::schema(name) {
        return Ok(view_schema(fields));
    }

    if let Some(view) = catalog.get_view(name) {
        crate::sql::definition_guard::view(&view)?;
        return Ok(view.schema);
    }

    if let Some(projection) = catalog.get_materialized_projection(name) {
        if let Some(definition) = &projection.materialized {
            crate::sql::definition_guard::projection(definition)?;
        }
        let materialized = projection.materialized.ok_or_else(|| {
            CassieError::Planner(format!(
                "materialized projection '{name}' is missing output schema"
            ))
        })?;
        return Ok(materialized.output_schema);
    }

    let Some(schema) = catalog.get_schema(name) else {
        // A statement that is typed before it is bound names a catalog view
        // without its schema.
        return virtual_views::schema(&format!("pg_catalog.{name}"))
            .map(view_schema)
            .ok_or_else(|| CassieError::CollectionNotFound(name.to_string()));
    };

    let fields = schema.fields.into_iter().map(|field| FieldSchema {
        name: field.name,
        data_type: field.data_type,
        nullable: true,
    });

    Ok(Schema {
        fields: fields.collect(),
    })
}

pub(super) fn infer_projection_schema_with_parameters(
    projection: &[SelectItem],
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Schema {
    projection_schema(
        projection,
        source_schema,
        user_functions,
        parameter_types,
        ProjectionMode::Output,
    )
}

pub(crate) fn infer_projection_expr_type(
    expr: &Expr,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    infer_expr_type(expr, source_schema, user_functions, parameter_types)
}

struct QualifiedWildcardContext<'a, 'scope> {
    source: &'a QuerySource,
    catalog: &'a Catalog,
    cte_scope: &'a super::CteScope<'scope>,
    ctes: &'a [CommonTableExpression],
    outer_ctes: &'a HashMap<String, Schema>,
    lookup: &'a Schema,
}

fn infer_select_projection_schema(
    projection: &[SelectItem],
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    wildcard_context: &QualifiedWildcardContext<'_, '_>,
    mode: ProjectionMode,
) -> Result<Schema, CassieError> {
    let mut fields = Vec::new();
    for item in projection {
        let expanded = match item {
            SelectItem::Wildcard => {
                let hidden = super::wildcard::hidden_identities(
                    &source_schema.fields,
                    wildcard_context.source,
                    wildcard_context.ctes,
                    wildcard_context.outer_ctes,
                    wildcard_context.catalog,
                    user_functions,
                );
                let shown = source_schema.fields.iter().enumerate();
                fields.extend(
                    shown
                        .filter(|(index, _)| !hidden.contains(index))
                        .map(|(_, field)| field.clone()),
                );
                continue;
            }
            SelectItem::Column { name, .. }
                if crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name) =>
            {
                super::aliases::qualified_wildcard_projection_items(
                    name,
                    wildcard_context.source,
                    wildcard_context.catalog,
                    wildcard_context.cte_scope,
                )?
            }
            _ => std::slice::from_ref(item).to_vec(),
        };
        fields.extend(
            projection_schema(
                &expanded,
                wildcard_context.lookup,
                user_functions,
                parameter_types,
                mode,
            )
            .fields,
        );
    }
    Ok(Schema { fields })
}

pub(super) fn schema_field_type(schema: &Schema, name: &str) -> Option<DataType> {
    if let Some(slot) = crate::sql::projection_slot::ProjectionSlot::parse(name) {
        return slot
            .schema_field(&schema.fields, |field| &field.name)
            .map(|field| field.data_type.clone());
    }
    let column = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
    let field_key = column.field_lookup_key();
    // A relation spelled alike comes before one that differs only in case.
    schema
        .fields
        .iter()
        .find(|field| column.is_qualified() && field.name == name)
        .or_else(|| {
            schema.fields.iter().find(|field| {
                column.is_qualified()
                    && crate::sql::ColumnIdentifierPath::parse(&field.name).is_ok_and(|candidate| {
                        candidate.is_qualified() && candidate.lookup_key() == column.lookup_key()
                    })
            })
        })
        .or_else(|| {
            schema.fields.iter().find(|field| {
                crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key()
                    == field_key
            })
        })
        // Some lists name their fields by the key itself, which quotes a name
        // such as `"Num"` already.
        .or_else(|| schema.fields.iter().find(|field| field.name == field_key))
        .map(|field| field.data_type.clone())
}

#[path = "inference_composite.rs"]
mod composite;
pub(crate) use composite::{composite_field_type, validate_field_access};
pub(crate) use expressions::row_of;
#[path = "inference_numeric.rs"]
mod numeric;
use numeric::{arithmetic_type, numeric_function_type, power_type};

pub(crate) fn infer_function_return_type(
    function: &FunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    if function
        .name
        .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION)
    {
        return expressions::infer_array_constructor_type(
            function,
            source_schema,
            user_functions,
            parameter_types,
        );
    }
    let result =
        infer_function_result_type(function, source_schema, user_functions, parameter_types)?;
    // These SQL conditional constructs have their own argument-derived type
    // policy; they are not ordinary PostgreSQL FuncExpr result descriptors.
    if crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::Coalesce
                | crate::sql::functions::FunctionId::NullIf
                | crate::sql::functions::FunctionId::Greatest
                | crate::sql::functions::FunctionId::Least
        )
    }) {
        Some(result)
    } else {
        Some(super::array_outputs::unmodified_result(result))
    }
}

fn infer_function_result_type(
    function: &FunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    let name = function.name.to_ascii_lowercase();
    if let Some(data_type) =
        types::temporal_function_type(function, source_schema, user_functions, parameter_types)
            .or_else(|| {
                super::extended_inference::function_type(
                    function,
                    source_schema,
                    user_functions,
                    parameter_types,
                )
                .or_else(|| {
                    numeric_function_type(function, source_schema, user_functions, parameter_types)
                })
            })
    {
        return Some(data_type);
    }
    if let Some(data_type) = primitive_cast_return_type(
        function,
        &name,
        source_schema,
        user_functions,
        parameter_types,
    ) {
        return Some(data_type);
    }
    let visible_routine = user_functions
        .get(&name)
        .or_else(|| {
            user_functions.values().find(|metadata| {
                crate::catalog::local_name(&metadata.name).eq_ignore_ascii_case(&name)
                    && metadata.args.len() == function.args.len()
            })
        })
        .filter(|metadata| {
            !crate::sql::functions::has_distinct_builtin_arity(
                &name,
                function.args.len(),
                metadata.args.len(),
            )
        });
    if let Some(metadata) = visible_routine {
        return Some(metadata.return_type.clone());
    }
    let metadata = crate::sql::functions::function(&name)?;
    infer_registered_function_return_type(
        function,
        &name,
        metadata,
        source_schema,
        user_functions,
        parameter_types,
    )
}

fn infer_registered_function_return_type(
    function: &FunctionCall,
    name: &str,
    metadata: &crate::sql::functions::ScalarFunction,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    if super::array_outputs::is_array_result(metadata.id) {
        let arguments = function
            .args
            .iter()
            .map(|argument| {
                infer_expr_type(argument, source_schema, user_functions, parameter_types)
                    .unwrap_or(DataType::Null)
            })
            .collect::<Vec<_>>();
        if let Some(kind) = super::array_outputs::result_type(metadata.id, &arguments) {
            return Some(kind);
        }
    }
    if let Some(data_type) = selected_ordered_set_return_type(
        function,
        metadata.id,
        source_schema,
        user_functions,
        parameter_types,
    ) {
        return Some(data_type);
    }
    if let crate::sql::functions::FunctionId::CollectionAggregate(
        crate::sql::functions::CollectionAggregate::Array,
    ) = metadata.id
    {
        let input = function
            .args
            .first()
            .and_then(|argument| {
                infer_expr_type(argument, source_schema, user_functions, parameter_types)
            })
            .unwrap_or(DataType::Text);
        let element = match input {
            DataType::Array(element) => *element,
            value => value,
        };
        return Some(DataType::Array(Box::new(element)));
    }
    if metadata.id == crate::sql::functions::FunctionId::StringAgg
        && function.args.first().and_then(|argument| {
            infer_expr_type(argument, source_schema, user_functions, parameter_types)
        }) == Some(DataType::Bytea)
    {
        return Some(DataType::Bytea);
    }
    if let Some(data_type) = metadata.return_type.fixed_type() {
        return Some(data_type);
    }
    infer_function_policy_return_type(
        function,
        name,
        metadata.return_type,
        source_schema,
        user_functions,
        parameter_types,
    )
}

fn infer_function_policy_return_type(
    function: &FunctionCall,
    name: &str,
    return_type: crate::sql::functions::FunctionReturnType,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    match return_type {
        crate::sql::functions::FunctionReturnType::NumberedElements => {
            let argument = infer_expr_type(
                function.args.first()?,
                source_schema,
                user_functions,
                parameter_types,
            )?;
            // A vector of a catalog is read as an array only when it is bound.
            super::array_outputs::numbered_elements(&argument).or_else(|| {
                let vector = super::catalog_vectors::array_type(function.args.first()?)?;
                super::array_outputs::numbered_elements(&vector)
            })
        }
        crate::sql::functions::FunctionReturnType::FirstComparedArgument => {
            first_compared_argument_return_type(
                function,
                name,
                source_schema,
                user_functions,
                parameter_types,
            )
        }
        crate::sql::functions::FunctionReturnType::FirstNonNullArgument => {
            let arguments = function
                .args
                .iter()
                .map(|argument| {
                    infer_expr_type(argument, source_schema, user_functions, parameter_types)
                })
                .collect::<Vec<_>>();
            Some(super::array_outputs::first_non_null_result(
                name, &arguments,
            ))
        }
        crate::sql::functions::FunctionReturnType::NumericArgument => function
            .args
            .first()
            .and_then(|expr| infer_expr_type(expr, source_schema, user_functions, parameter_types))
            .map(|data_type| match data_type {
                DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Extended(
                    crate::types::extended::ExtendedType::Numeric(_)
                    | crate::types::extended::ExtendedType::Real,
                ) => data_type,
                _ => DataType::Float,
            })
            .or(Some(DataType::Float)),
        crate::sql::functions::FunctionReturnType::SumArgument => function
            .args
            .first()
            .and_then(|expr| infer_expr_type(expr, source_schema, user_functions, parameter_types))
            .map(|data_type| crate::types::extended::numeric_types::sum(&data_type))
            .or(Some(DataType::Float)),
        _ => None,
    }
}

fn first_compared_argument_return_type(
    function: &FunctionCall,
    name: &str,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    let argument_types = function
        .args
        .iter()
        .map(|argument| match argument {
            // A quoted literal takes the type of the other arguments.
            Expr::StringLiteral(_) => DataType::Null,
            argument => infer_expr_type(argument, source_schema, user_functions, parameter_types)
                .unwrap_or(DataType::Null),
        })
        .collect::<Vec<_>>();
    super::conditional_types::result_type(name, &argument_types).ok()
}

fn primitive_cast_return_type(
    function: &FunctionCall,
    name: &str,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    let target = crate::sql::functions::primitive_casts::candidate(function)?;
    let source = infer_expr_type(
        &function.args[0],
        source_schema,
        user_functions,
        parameter_types,
    );
    let exact = user_functions.get(name).is_some_and(|metadata| {
        metadata.args.len() == 1 && source.as_ref() == Some(&metadata.args[0].data_type)
    });
    (crate::sql::functions::primitive_casts::unknown_literal(&function.args[0])
        || !exact && (!user_functions.contains_key(name) || source.is_some()))
    .then_some(target.data_type)
}

#[path = "inference_ordered_set.rs"]
mod ordered_set;
use ordered_set::selected_ordered_set_return_type;

#[cfg(test)]
#[path = "inference_tests.rs"]
mod tests;
