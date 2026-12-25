//! Visible column shape of a `SELECT *` expansion.
//!
//! Every source uses the same authoritative source schema as type inference.
//! Physical row identities are execution details and never become wildcard
//! output here.

use super::inference::{
    append_source_qualifiers, infer_projection_schema_with_parameters,
    infer_source_schema_with_outer,
};
use super::source_schema::visible_or_declared_functions;
use super::{
    Catalog, CommonTableExpression, CteQuery, DataType, FieldSchema, HashMap, HashSet, QuerySource,
    Schema, SelectItem, SelectStatement,
};
use cassie_runtime::CassieError;

type WildcardScope = HashMap<String, Vec<FieldSchema>>;

pub(crate) fn source_row_fields(
    source: &QuerySource,
    scope: &HashMap<String, Vec<FieldSchema>>,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Vec<FieldSchema>, CassieError> {
    source_fields(source, scope, catalog, user_functions, &[], None)
}

/// The fields of the rows that a `*` over `source` returns.
pub(crate) fn star_row_fields(
    source: &QuerySource,
    scope: &HashMap<String, Vec<FieldSchema>>,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Vec<FieldSchema>, CassieError> {
    source_row_fields(source, scope, catalog, user_functions)
}

/// The positions of the inferred columns `fields` of `source` that `*` leaves
/// out: the row identities, if a joined relation has a real `id`.
pub(super) fn hidden_identities(
    _fields: &[FieldSchema],
    _source: &QuerySource,
    _ctes: &[CommonTableExpression],
    _outer: &HashMap<String, Schema>,
    _catalog: &Catalog,
    _user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Vec<usize> {
    Vec::new()
}

pub(crate) fn cte_row_fields(
    cte: &CommonTableExpression,
    scope: &HashMap<String, Vec<FieldSchema>>,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Vec<FieldSchema>, CassieError> {
    cte_row_fields_with_parameters(cte, scope, catalog, user_functions, &[])
}

pub(super) fn cte_row_fields_with_parameters(
    cte: &CommonTableExpression,
    scope: &WildcardScope,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Vec<FieldSchema>, CassieError> {
    let resolved = cte_scope(
        std::slice::from_ref(cte),
        scope,
        catalog,
        user_functions,
        parameter_types,
    )?;
    Ok(resolved.get(&cte.name).cloned().unwrap_or_default())
}

pub(super) fn cte_source_fields_with_parameters(
    cte: &CommonTableExpression,
    scope: &WildcardScope,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Vec<super::inference::SourceField>, CassieError> {
    let statement = match &cte.query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    let select = super::cte_bodies::select_view(statement)
        .ok_or_else(|| CassieError::Planner("CTE body must be a SELECT statement".into()))?;
    let outer = lookup_cte_schemas(scope);
    let mut fields = super::inference::infer_select_source_fields(
        &select,
        catalog,
        &outer,
        user_functions,
        parameter_types,
        None,
    )?;
    if !cte.aliases.is_empty() && !cte.aliases.iter().any(|alias| alias == "*") {
        let mut visible = 0;
        for field in &mut fields {
            if field.hidden {
                continue;
            }
            if let Some(alias) = cte.aliases.get(visible) {
                field.visible.clone_from(alias);
            }
            visible += 1;
        }
    }
    let mut output = fields
        .iter()
        .filter(|field| !field.hidden)
        .map(|field| FieldSchema {
            name: field.visible.clone(),
            data_type: field.data_type.clone(),
            nullable: field.nullable,
        })
        .collect::<Vec<_>>();
    let before = output.len();
    append_generated_cte_fields(cte, &mut output, user_functions)?;
    fields.extend(
        output
            .into_iter()
            .skip(before)
            .map(|field| super::inference::SourceField::from_field(field, vec![cte.name.clone()])),
    );
    Ok(fields)
}

/// Returns the visible fields `SELECT *` over `source` yields, in row order.
///
/// # Errors
///
/// Returns an error when a referenced relation or CTE body cannot be inferred.
pub(crate) fn wildcard_output_fields(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<Vec<FieldSchema>, CassieError> {
    wildcard_output_fields_with_parameters(source, ctes, catalog, user_functions, &[])
}

/// Returns displayed wildcard fields. The boolean compatibility result is
/// always false because physical identity is not part of SQL output.
pub(crate) fn wildcard_output_fields_and_identity(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<(Vec<FieldSchema>, bool), CassieError> {
    wildcard_output_shape_with_parameters(source, ctes, catalog, user_functions, &[], None)
}

pub(super) fn wildcard_output_fields_with_parameters(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<Vec<FieldSchema>, CassieError> {
    held_star_fields(source, ctes, catalog, user_functions, parameter_types, None)
}

/// [`wildcard_output_fields_and_identity`] for a source that can read the
/// columns `outer` of the relations around it.
pub(crate) fn wildcard_output_shape_with_parameters(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer: Option<&Schema>,
) -> Result<(Vec<FieldSchema>, bool), CassieError> {
    let fields = held_star_fields(
        source,
        ctes,
        catalog,
        user_functions,
        parameter_types,
        outer,
    )?;
    Ok((fields, false))
}

/// The fields that `*` over `source` yields under their visible names.
pub(super) fn held_star_fields(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer: Option<&Schema>,
) -> Result<Vec<FieldSchema>, CassieError> {
    let functions = visible_or_declared_functions(user_functions, catalog);
    let scope = cte_scope(
        ctes,
        &WildcardScope::new(),
        catalog,
        &functions,
        parameter_types,
    )?;
    source_fields(source, &scope, catalog, &functions, parameter_types, outer)
}

/// The columns that a `*` in the list of `select` stands for, or `None` when
/// they cannot be told from its source and the CTEs around it.
pub(super) fn star_fields(
    select: &SelectStatement,
    outer: &super::CteScope<'_>,
    catalog: &Catalog,
) -> Option<Vec<FieldSchema>> {
    let outer = outer
        .iter()
        .map(|(name, binding)| (name.clone(), binding.row_fields.clone()))
        .collect();
    let none = HashMap::new();
    let functions = visible_or_declared_functions(&none, catalog);
    let scope = cte_scope(&select.ctes, &outer, catalog, &functions, &[]).ok()?;
    source_fields(&select.source, &scope, catalog, &functions, &[], None).ok()
}

fn cte_scope(
    ctes: &[CommonTableExpression],
    outer: &WildcardScope,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Result<WildcardScope, CassieError> {
    let mut scope = outer.clone();
    for cte in ctes {
        let statement = match &cte.query {
            CteQuery::Simple(statement) => statement,
            CteQuery::Recursive { base, .. } => base,
        };
        let Some(select) = super::cte_bodies::select_view(statement) else {
            return Err(CassieError::Planner(
                "CTE body must be a SELECT statement".into(),
            ));
        };
        let mut fields = select_fields(
            &select,
            &scope,
            catalog,
            user_functions,
            parameter_types,
            None,
        )?;
        // Same rule as the executor's CTE row renaming: the column list
        // renames the body's output positionally unless it holds `*`.
        if !cte.aliases.is_empty() && !cte.aliases.iter().any(|alias| alias == "*") {
            for (index, field) in fields.iter_mut().enumerate() {
                if let Some(alias) = cte.aliases.get(index) {
                    field.name.clone_from(alias);
                }
            }
        }
        append_generated_cte_fields(cte, &mut fields, user_functions)?;
        scope.insert(cte.name.clone(), fields);
    }
    Ok(scope)
}

fn append_generated_cte_fields(
    cte: &CommonTableExpression,
    fields: &mut Vec<FieldSchema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<(), CassieError> {
    append_search_cycle_fields(
        &cte.name,
        fields,
        cte.search.as_ref(),
        cte.cycle.as_ref(),
        user_functions,
    )
}

pub(super) fn append_search_cycle_fields(
    cte_name: &str,
    fields: &mut Vec<FieldSchema>,
    search: Option<&crate::sql::ast::CteSearch>,
    cycle: Option<&crate::sql::ast::CteCycle>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<(), CassieError> {
    let mut names = fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<HashSet<_>>();
    for key in search
        .into_iter()
        .flat_map(|search| search.by.iter())
        .chain(cycle.into_iter().flat_map(|cycle| cycle.by.iter()))
    {
        if !fields.iter().any(|field| field.name == *key) {
            return Err(CassieError::Planner(format!(
                "CTE '{cte_name}' SEARCH or CYCLE key '{key}' is not an output column"
            )));
        }
    }
    if let Some(cycle) = cycle {
        for key in &cycle.by {
            let field = fields
                .iter()
                .find(|field| field.name == *key)
                .ok_or_else(|| {
                    CassieError::Planner(format!(
                        "CTE '{cte_name}' CYCLE key '{key}' is not an output column"
                    ))
                })?;
            if !crate::sql::functions::has_distinct_equality(&field.data_type) {
                return Err(CassieError::Unsupported(format!(
                    "CYCLE key type '{}' does not support equality",
                    field.data_type.type_name()
                )));
            }
        }
    }
    if let Some(search) = search {
        push_generated_field(
            &mut names,
            fields,
            cte_name,
            &search.sequence_column,
            DataType::Text,
        )?;
    }
    if let Some(cycle) = cycle {
        let source = Schema {
            fields: fields.clone(),
        };
        let mark_type =
            super::inference::infer_expr_type(&cycle.mark_value, &source, user_functions, &[])
                .ok_or_else(|| CassieError::Planner("cannot infer CYCLE mark type".into()))?;
        let default_type =
            super::inference::infer_expr_type(&cycle.default_value, &source, user_functions, &[])
                .ok_or_else(|| CassieError::Planner("cannot infer CYCLE default type".into()))?;
        let mark_type = match (mark_type, default_type) {
            (DataType::Null, DataType::Null) => DataType::Text,
            (DataType::Null, other) | (other, DataType::Null) => other,
            (mark, default) if mark == default => mark,
            (mark, default) => cassie_binder::conditional::common_case_type(mark, default)
                .ok_or_else(|| {
                    CassieError::Planner(
                        "CYCLE mark and default values have incompatible types".into(),
                    )
                })?,
        };
        if !cycle_mark_type_has_inequality_operator(&mark_type) {
            return Err(CassieError::Unsupported(format!(
                "CYCLE mark type '{}' does not support inequality",
                mark_type.type_name()
            )));
        }
        push_generated_field(&mut names, fields, cte_name, &cycle.mark_column, mark_type)?;
        push_generated_field(
            &mut names,
            fields,
            cte_name,
            &cycle.path_column,
            DataType::Text,
        )?;
    }
    Ok(())
}

fn cycle_mark_type_has_inequality_operator(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Boolean
            | DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
            | DataType::Uuid
            | DataType::Extended(
                crate::types::extended::ExtendedType::Numeric(_)
                    | crate::types::extended::ExtendedType::Real
            )
    )
}

fn push_generated_field(
    names: &mut HashSet<String>,
    fields: &mut Vec<FieldSchema>,
    cte_name: &str,
    name: &str,
    data_type: DataType,
) -> Result<(), CassieError> {
    if !names.insert(name.to_owned()) {
        return Err(CassieError::Planner(format!(
            "CTE '{cte_name}' generated column '{name}' duplicates an output column"
        )));
    }
    fields.push(FieldSchema {
        name: name.to_owned(),
        data_type,
        nullable: false,
    });
    Ok(())
}

fn select_fields(
    select: &SelectStatement,
    outer: &WildcardScope,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Vec<FieldSchema>, CassieError> {
    let scope = cte_scope(
        &select.ctes,
        outer,
        catalog,
        user_functions,
        parameter_types,
    )?;
    let mut fields = Vec::new();
    let mut lookup: Option<Schema> = None;
    for item in &select.projection {
        if matches!(item, SelectItem::Wildcard) {
            let source = source_fields(
                &select.source,
                &scope,
                catalog,
                user_functions,
                parameter_types,
                outer_fields,
            )?;
            fields.extend(source);
            continue;
        }
        if lookup.is_none() {
            let cte_schemas = lookup_cte_schemas(&scope);
            let mut schema = infer_source_schema_with_outer(
                &select.source,
                catalog,
                &cte_schemas,
                user_functions,
                false,
                parameter_types,
                outer_fields,
            )?;
            if outer_fields.is_some() || select.projection.iter().any(is_qualified_star) {
                append_source_qualifiers(&select.source, catalog, &cte_schemas, &mut schema)?;
            }
            if let Some(outer) = outer_fields {
                // Inner names precede outer names; outer fields are available
                // only for typing explicit items, never wildcard expansion.
                schema.fields.extend(outer.fields.iter().cloned());
            }
            lookup = Some(schema);
        }
        if let Some(schema) = &lookup {
            fields.extend(
                infer_projection_schema_with_parameters(
                    &listed_items(item, &select.source, catalog, &scope)?,
                    schema,
                    user_functions,
                    parameter_types,
                )
                .fields,
            );
        }
    }
    if let Some(set) = &select.set {
        let right = select_fields(
            &set.right,
            &scope,
            catalog,
            user_functions,
            parameter_types,
            outer_fields,
        )?;
        super::inference::resolve_set_types(&mut fields, &right);
    }
    Ok(fields)
}

fn is_qualified_star(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Column { name, .. }
        if crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name))
}

/// The items that `item` of a list over `source` stands for: each column of the
/// relation of a `relation.*`, else `item` itself.
fn listed_items(
    item: &SelectItem,
    source: &QuerySource,
    catalog: &Catalog,
    scope: &WildcardScope,
) -> Result<Vec<SelectItem>, CassieError> {
    let SelectItem::Column { name, .. } = item else {
        return Ok(vec![item.clone()]);
    };
    if !is_qualified_star(item) {
        return Ok(vec![item.clone()]);
    }
    let ctes: super::CteScope<'_> = scope
        .iter()
        .map(|(name, fields)| {
            let binding = super::CteBinding {
                visible: fields.iter().map(|field| field.name.clone()).collect(),
                row_fields: fields.clone(),
                identities: Vec::new(),
            };
            (name.clone(), binding)
        })
        .collect();
    super::aliases::qualified_wildcard_projection_items(name, source, catalog, &ctes)
}

fn source_fields(
    source: &QuerySource,
    scope: &WildcardScope,
    catalog: &Catalog,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Vec<FieldSchema>, CassieError> {
    let cte_schemas = lookup_cte_schemas(scope);
    super::inference::infer_source_output(
        source,
        catalog,
        &cte_schemas,
        user_functions,
        parameter_types,
        outer_fields,
    )
    .map(|schema| schema.fields)
}

/// Whether typing `source` must include columns from relations to its left or
/// an enclosing query level.
pub(super) fn source_consumes_outer_fields(source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_consumes_outer_fields(source)
        }
        QuerySource::Subquery { lateral, .. } | QuerySource::TableFunction { lateral, .. } => {
            *lateral
        }
        QuerySource::Join { left, right, .. } => {
            source_consumes_outer_fields(left) || source_consumes_outer_fields(right)
        }
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

fn lookup_cte_schemas(scope: &WildcardScope) -> HashMap<String, Schema> {
    scope
        .iter()
        .map(|(name, fields)| {
            (
                name.clone(),
                Schema {
                    fields: fields.clone(),
                },
            )
        })
        .collect()
}

pub(super) fn relation_fields(
    catalog: &Catalog,
    name: &str,
) -> Result<Vec<FieldSchema>, CassieError> {
    let path = crate::sql::IdentifierPath::parse(name).map_err(CassieError::Planner)?;
    super::inference::infer_source_output(
        &QuerySource::Collection(path),
        catalog,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        None,
    )
    .map(|schema| schema.fields)
}

#[cfg(test)]
mod cycle_key_tests {
    use super::{append_search_cycle_fields, source_consumes_outer_fields};
    use crate::sql::ast::{CteCycle, Expr, QuerySource, QueryStatement};
    use crate::types::{DataType, FieldSchema};

    #[test]
    fn should_reject_cycle_key_arrays_without_element_equality() {
        // Arrange
        let cycle = CteCycle {
            by: vec!["node".to_owned()],
            mark_column: "is_cycle".to_owned(),
            mark_value: Expr::BoolLiteral(true),
            default_value: Expr::BoolLiteral(false),
            path_column: "path".to_owned(),
        };
        let mut fields = vec![FieldSchema {
            name: "node".to_owned(),
            data_type: DataType::Array(Box::new(DataType::Json)),
            nullable: false,
        }];

        // Act
        let result = append_search_cycle_fields(
            "walk",
            &mut fields,
            None,
            Some(&cycle),
            &std::collections::HashMap::new(),
        );

        // Assert
        assert!(result
            .expect_err("array element type JSON has no PostgreSQL equality operator")
            .to_string()
            .contains("CYCLE key type 'json[]' does not support equality"));
    }

    #[test]
    fn should_detect_lateral_mutation_binding_through_every_source_wrapper() {
        // Arrange
        let parsed = crate::sql::parse_statement(
            "SELECT * FROM base AS b CROSS JOIN LATERAL \
             (SELECT b.n FROM unnest(b.items) AS u(v)) AS s",
        )
        .expect("lateral source");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let consumes = source_consumes_outer_fields(&select.source);
        let plain = QuerySource::SingleRow;

        // Assert
        assert!(consumes);
        assert!(!source_consumes_outer_fields(&plain));
    }

    #[test]
    fn should_detect_a_lateral_table_function_below_an_alias() {
        // Arrange
        let parsed =
            crate::sql::parse_statement("SELECT * FROM base CROSS JOIN unnest(items) AS u(v)")
                .expect("implicit lateral function");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let consumes = source_consumes_outer_fields(&select.source);

        // Assert
        assert!(consumes);
    }
}
