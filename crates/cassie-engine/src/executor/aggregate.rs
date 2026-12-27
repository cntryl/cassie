use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use crate::catalog::FunctionMeta;
use crate::sql::ast::{
    CommonTableExpression, Expr, FunctionCall, QuerySource, SelectItem, WindowFunctionCall,
};
use crate::types::row_identity::is_row_identity_column;
use crate::types::{DataType, FieldSchema, Schema};
use cassie_catalog::CollectionSchema;
use cassie_runtime::ColumnMeta;

#[must_use]
pub fn columns_from_projection<S: BuildHasher>(
    projection: &[SelectItem],
    collection_schema: Option<&CollectionSchema>,
    user_functions: &HashMap<String, FunctionMeta, S>,
) -> Vec<ColumnMeta> {
    columns_from_projection_with_parameter_oids(projection, collection_schema, user_functions, &[])
}

#[must_use]
pub fn columns_from_projection_with_parameter_oids<S: BuildHasher>(
    projection: &[SelectItem],
    collection_schema: Option<&CollectionSchema>,
    user_functions: &HashMap<String, FunctionMeta, S>,
    parameter_type_oids: &[i32],
) -> Vec<ColumnMeta> {
    columns_from_projection_with_wildcard(
        projection,
        collection_schema,
        None,
        user_functions,
        parameter_type_oids,
    )
}

/// Resolves the row shape `SELECT *` expands to for `logical`'s source, or
/// `None` when the projection has no wildcard or the source cannot be
/// inferred (callers then keep the collection-schema expansion).
#[must_use]
pub(crate) fn wildcard_fields_for_plan(
    catalog: &crate::catalog::Catalog,
    logical: &crate::planner::logical::LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Option<Vec<FieldSchema>> {
    wildcard_shape_for_plan(catalog, logical, user_functions).map(|(fields, _)| fields)
}

/// Resolves displayed wildcard fields and the projected internal identity.
#[must_use]
pub(crate) fn wildcard_shape_for_plan(
    catalog: &crate::catalog::Catalog,
    logical: &crate::planner::logical::LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Option<(Vec<FieldSchema>, bool)> {
    if !logical
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return None;
    }
    crate::sql::binder::wildcard_output_fields_and_identity(
        &logical.source,
        &logical.ctes,
        catalog,
        user_functions,
    )
    .ok()
}

/// Compatibility entry point. Identity provenance is resolved before DML
/// result metadata is built, so an output named `id` is never renamed by
/// spelling here.
pub(crate) fn normalize_dml_returning_identity_columns(
    _columns: &mut [ColumnMeta],
    _returning: &[SelectItem],
    _schema_has_id: bool,
) {
}

/// Builds result columns, expanding `*` to `wildcard_fields` when the caller
/// resolved the source's row shape (see `sql::binder::wildcard_output_fields`).
#[must_use]
pub(crate) fn columns_from_projection_with_wildcard<S: BuildHasher>(
    projection: &[SelectItem],
    collection_schema: Option<&CollectionSchema>,
    wildcard_fields: Option<&[FieldSchema]>,
    user_functions: &HashMap<String, FunctionMeta, S>,
    parameter_type_oids: &[i32],
) -> Vec<ColumnMeta> {
    if projection.is_empty() {
        // A zero-column `SELECT FROM t` describes no columns.
        return Vec::new();
    }

    let source_schema = projection_source_schema(collection_schema);
    let user_functions = user_functions
        .iter()
        .map(|(name, metadata)| (name.clone(), metadata.clone()))
        .collect::<HashMap<_, _>>();

    let mut columns = projection
        .iter()
        .flat_map(|item| match item {
            SelectItem::Wildcard => wildcard_columns(collection_schema, wildcard_fields),
            SelectItem::Column { name, alias } => {
                let data_type = column_data_type(name, collection_schema);
                let output_name = alias.clone().unwrap_or_else(|| {
                    crate::sql::ColumnIdentifierPath::parse(name)
                        .map_or_else(|_| name.clone(), |column| column.implicit_output_label())
                });
                vec![ColumnMeta::from_data_type(output_name, &data_type)]
            }
            SelectItem::Function { function, alias } => {
                let expression = Expr::Function(Box::new(function.clone()));
                let data_type = crate::sql::binder::infer_projection_expr_type(
                    &expression,
                    &source_schema,
                    &user_functions,
                    parameter_type_oids,
                )
                .unwrap_or(DataType::Text);
                vec![ColumnMeta::from_data_type(
                    alias.clone().unwrap_or_else(|| function.name.clone()),
                    &data_type,
                )]
            }
            SelectItem::Expr { expr, alias } => {
                let data_type = crate::sql::binder::infer_projection_expr_type(
                    expr,
                    &source_schema,
                    &user_functions,
                    parameter_type_oids,
                )
                .unwrap_or(DataType::Text);
                vec![ColumnMeta::from_data_type(
                    alias.clone().unwrap_or_else(|| expr.implicit_output_name()),
                    &data_type,
                )]
            }
            SelectItem::WindowFunction { function, alias } => {
                let data_type = window_result_type(
                    function,
                    &source_schema,
                    &user_functions,
                    parameter_type_oids,
                );
                vec![ColumnMeta::from_data_type(
                    alias.clone().unwrap_or_else(|| function.name.clone()),
                    &data_type,
                )]
            }
        })
        .collect::<Vec<_>>();
    apply_percentile_array_oids(projection, &mut columns);
    apply_void_function_oids(projection, &mut columns);
    columns
}

/// Applies PostgreSQL's output-only pseudo-type identity to direct `void`
/// function projections without adding `void` to Cassie's persisted type set.
pub(crate) fn apply_void_function_oids(projection: &[SelectItem], columns: &mut [ColumnMeta]) {
    if projection.len() != columns.len()
        || projection
            .iter()
            .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return;
    }
    for (item, column) in projection.iter().zip(columns) {
        let is_void = match item {
            SelectItem::Function { function, .. } => is_void_result_function(function),
            SelectItem::Expr { expr, .. } => is_void_result_expression(expr),
            _ => false,
        };
        if is_void {
            column.type_oid = 2278;
            column.typlen = 4;
            column.atttypmod = -1;
        }
    }
}

/// Applies PostgreSQL's internal one-byte `char` identity to the
/// selected `pg_type` result columns without changing Cassie's SQL text type.
pub(crate) fn apply_pg_type_kind_oid(
    source: &crate::sql::ast::QuerySource,
    projection: &[SelectItem],
    columns: &mut [ColumnMeta],
) {
    for (item, column) in projection.iter().zip(columns.iter_mut()) {
        if matches!(
            item,
            SelectItem::Expr {
                expr: Expr::ArraySubscript { array, .. },
                ..
            } if matches!(array.as_ref(), Expr::Cast { data_type: DataType::Name, .. })
        ) {
            apply_internal_char_identity(column);
        }
    }
    if !query_source_contains_pg_type(source) {
        return;
    }
    let direct_pg_type = query_source_is_relation(source, "pg_catalog.pg_type");
    let only_wildcard = matches!(projection, [SelectItem::Wildcard]);

    if projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        for column in columns {
            if column.name.eq_ignore_ascii_case("typtype")
                || (direct_pg_type && only_wildcard && is_pg_type_char_column(&column.name))
            {
                apply_internal_char_identity(column);
            }
        }
        return;
    }

    for (item, column) in projection.iter().zip(columns) {
        if is_pg_type_kind_column(item, direct_pg_type) {
            apply_internal_char_identity(column);
        }
    }
}

fn query_source_is_relation(source: &crate::sql::ast::QuerySource, relation: &str) -> bool {
    use crate::sql::ast::QuerySource;
    match source {
        QuerySource::Collection(name) => name.to_string().eq_ignore_ascii_case(relation),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            query_source_is_relation(source, relation)
        }
        _ => false,
    }
}

/// PostgreSQL catalog attributes with the internal one-byte "char" identity.
pub(crate) fn internal_char_columns(
    source: &crate::sql::ast::QuerySource,
) -> &'static [&'static str] {
    if query_source_is_relation(source, "pg_catalog.pg_class") {
        &["relkind", "relpersistence", "relreplident"]
    } else if query_source_is_relation(source, "pg_catalog.pg_am") {
        &["amtype"]
    } else if query_source_is_relation(source, "pg_catalog.pg_attribute") {
        &[
            "attidentity",
            "attgenerated",
            "attstorage",
            "attcompression",
        ]
    } else if query_source_is_relation(source, "pg_catalog.pg_type") {
        &["typtype", "typcategory", "typdelim", "typalign"]
    } else if query_source_is_relation(source, "pg_catalog.pg_constraint") {
        &["contype"]
    } else if query_source_is_relation(source, "pg_catalog.pg_proc") {
        &["prokind", "provolatile", "proparallel"]
    } else {
        &[]
    }
}

/// The join's qualified references keep their original catalog identity.
/// A user column of the same name in a different input stays an ordinary type.
pub(crate) fn joined_char_references(source: &QuerySource) -> HashSet<String> {
    fn collect(source: &QuerySource, names: &mut HashSet<String>) {
        match source {
            QuerySource::Join { left, right, .. } => {
                collect(left, names);
                collect(right, names);
            }
            QuerySource::Aliased {
                alias,
                column_aliases,
                ..
            } if column_aliases.is_empty() => {
                let columns = internal_char_columns(source);
                if !columns.is_empty() {
                    let qualifier = cassie_binder::aliases::qualifier(alias);
                    for name in columns {
                        names.insert(format!("{qualifier}.{name}"));
                    }
                }
            }
            QuerySource::Collection(table) => {
                let columns = internal_char_columns(source);
                if !columns.is_empty() {
                    for qualifier in crate::catalog::qualifier_variants(table) {
                        for name in columns {
                            names.insert(format!("{qualifier}.{name}"));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut names = HashSet::new();
    if matches!(source, QuerySource::Join { .. }) {
        collect(source, &mut names);
    }
    names
}

/// Apply internal char identity to direct catalog columns.
pub(crate) fn apply_pg_attribute_identity_oid(
    source: &crate::sql::ast::QuerySource,
    projection: &[SelectItem],
    columns: &mut [ColumnMeta],
) {
    let names = internal_char_columns(source);
    if names.is_empty() {
        let references = joined_char_references(source);
        if !references.is_empty() {
            for (item, column) in projection.iter().zip(columns) {
                if matches!(item, SelectItem::Column { name, .. } if references.contains(name)) {
                    apply_internal_char_identity(column);
                }
            }
        }
        return;
    }
    if query_source_is_relation(source, "pg_catalog.pg_type") {
        return;
    }
    if matches!(projection, [SelectItem::Wildcard]) {
        for column in columns {
            if names.contains(&column.name.as_str()) {
                apply_internal_char_identity(column);
            }
        }
    } else if !projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard))
    {
        for (item, column) in projection.iter().zip(columns) {
            if matches!(item, SelectItem::Column { name, .. } if crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|name| names.contains(&name.implicit_output_label().as_str())))
            {
                apply_internal_char_identity(column);
            }
        }
    }
}

fn query_source_contains_pg_type(source: &crate::sql::ast::QuerySource) -> bool {
    use crate::sql::ast::QuerySource;
    match source {
        QuerySource::Collection(name) => {
            name.to_string().eq_ignore_ascii_case("pg_catalog.pg_type")
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            query_source_contains_pg_type(source)
        }
        QuerySource::Join { left, right, .. } => {
            query_source_contains_pg_type(left) || query_source_contains_pg_type(right)
        }
        QuerySource::Subquery { select, .. } => query_source_contains_pg_type(&select.source),
        QuerySource::Values { .. }
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::SingleRow => false,
    }
}

fn is_pg_type_kind_column(item: &SelectItem, direct_pg_type: bool) -> bool {
    match item {
        SelectItem::Column { name, .. } => {
            crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|column| {
                let name = column.implicit_output_label();
                name.eq_ignore_ascii_case("typtype")
                    || (direct_pg_type && is_pg_type_char_column(&name))
            })
        }
        _ => false,
    }
}

/// The `pg_type` columns besides `typtype` that are `"char"` when read directly.
fn is_pg_type_char_column(name: &str) -> bool {
    name.eq_ignore_ascii_case("typcategory")
        || name.eq_ignore_ascii_case("typdelim")
        || name.eq_ignore_ascii_case("typalign")
}

fn apply_internal_char_identity(column: &mut ColumnMeta) {
    "char".clone_into(&mut column.data_type);
    column.type_oid = 18;
    column.typlen = 1;
    column.atttypmod = -1;
}

fn is_void_function(function: &FunctionCall) -> bool {
    crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        matches!(
            metadata.id,
            crate::sql::functions::FunctionId::AdvisoryWait
                | crate::sql::functions::FunctionId::AdvisoryRelease
                | crate::sql::functions::FunctionId::PgSleep
                | crate::sql::functions::FunctionId::PgSleepFor
                | crate::sql::functions::FunctionId::PgSleepUntil
        )
    })
}

fn is_void_result_function(function: &FunctionCall) -> bool {
    if is_void_function(function) {
        return true;
    }
    let is_coalesce = crate::sql::functions::function(&function.name)
        .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::Coalesce);
    is_coalesce
        && function.args.iter().any(is_void_result_expression)
        && function.args.iter().all(is_void_or_null_result_expression)
}

fn is_void_result_expression(expression: &Expr) -> bool {
    match expression {
        Expr::Function(function) => is_void_result_function(function),
        Expr::Case {
            branches,
            else_expr,
            ..
        } => {
            let has_void_result = branches
                .iter()
                .any(|(_, result)| is_void_result_expression(result))
                || else_expr.as_deref().is_some_and(is_void_result_expression);
            has_void_result
                && branches
                    .iter()
                    .all(|(_, result)| is_void_or_null_result_expression(result))
                && else_expr
                    .as_deref()
                    .is_none_or(is_void_or_null_result_expression)
        }
        _ => false,
    }
}

fn is_void_or_null_result_expression(expression: &Expr) -> bool {
    matches!(expression, Expr::Null) || is_void_result_expression(expression)
}

/// Applies PostgreSQL's built-in array OID to percentile array results whose
/// evaluator carrier does not retain the SQL array type identity.
pub(crate) fn apply_percentile_array_oids(projection: &[SelectItem], columns: &mut [ColumnMeta]) {
    let _ =
        apply_percentile_array_oids_for_query(&QuerySource::SingleRow, &[], projection, columns);
}

pub(crate) fn apply_percentile_array_oids_for_query(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    projection: &[SelectItem],
    columns: &mut [ColumnMeta],
) -> Vec<usize> {
    if projection.len() != columns.len()
        || projection
            .iter()
            .any(|item| matches!(item, SelectItem::Wildcard))
    {
        return Vec::new();
    }
    let mut array_text_columns = Vec::new();
    for (index, (item, column)) in projection.iter().zip(columns).enumerate() {
        let Ok(data_type) = DataType::parse_sql(&column.data_type) else {
            continue;
        };
        let output_oid = match item {
            SelectItem::Function { function, .. } => {
                percentile_array_output_oid(function, &data_type)
            }
            SelectItem::Expr {
                expr: Expr::Function(function),
                ..
            } => percentile_array_output_oid(function, &data_type),
            SelectItem::Column { name, .. } => {
                crate::sql::functions::percentile_function_for_column(source, ctes, name).and_then(
                    |function_id| percentile_array_output_oid_for_id(function_id, &data_type),
                )
            }
            SelectItem::Expr {
                expr: Expr::Column(name),
                ..
            } => crate::sql::functions::percentile_function_for_column(source, ctes, name)
                .and_then(|function_id| {
                    percentile_array_output_oid_for_id(function_id, &data_type)
                }),
            _ => None,
        };
        if let Some(oid) = output_oid {
            column.type_oid = oid;
            array_text_columns.push(index);
        }
    }
    array_text_columns
}

mod recursive_identity;
pub(crate) use recursive_identity::apply_recursive_cte_record_oids_for_query;

pub(crate) fn percentile_array_output_oid(
    function: &FunctionCall,
    data_type: &DataType,
) -> Option<i64> {
    let metadata = crate::sql::functions::function(&function.name)?;
    percentile_array_output_oid_for_id(metadata.id, data_type)
}

fn percentile_array_output_oid_for_id(
    function_id: crate::sql::functions::FunctionId,
    data_type: &DataType,
) -> Option<i64> {
    if !matches!(
        function_id,
        crate::sql::functions::FunctionId::PercentileCont
            | crate::sql::functions::FunctionId::PercentileDisc
    ) {
        return None;
    }
    let DataType::Array(element) = data_type else {
        return None;
    };
    let element_oid = u32::try_from(element.type_oid()).ok()?;
    cassie_catalog::builtin_identity::builtin_array_oid(element_oid).map(i64::from)
}

fn wildcard_columns(
    collection_schema: Option<&CollectionSchema>,
    wildcard_fields: Option<&[FieldSchema]>,
) -> Vec<ColumnMeta> {
    if let Some(fields) = wildcard_fields {
        fields
            .iter()
            .map(|field| ColumnMeta::from_data_type(field.name.clone(), &field.data_type))
            .collect()
    } else if let Some(collection_schema) = collection_schema {
        if crate::catalog::virtual_views::schema(&collection_schema.collection).is_some() {
            collection_schema
                .fields
                .iter()
                .map(|field| ColumnMeta::from_data_type(field.name.clone(), &field.data_type))
                .collect()
        } else {
            let mut seen = HashSet::new();
            collection_schema
                .fields
                .iter()
                .filter(|field| {
                    seen.insert(crate::sql::ColumnIdentifierPath::stored_field_key(
                        &field.name,
                    ))
                })
                .map(|field| ColumnMeta::from_data_type(field.name.clone(), &field.data_type))
                .collect()
        }
    } else {
        vec![ColumnMeta::from_data_type("*", &DataType::Text)]
    }
}

fn window_result_type(
    function: &WindowFunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, FunctionMeta>,
    parameter_type_oids: &[i32],
) -> DataType {
    crate::sql::binder::infer_window_return_type(
        function,
        source_schema,
        user_functions,
        parameter_type_oids,
    )
}

fn projection_source_schema(collection_schema: Option<&CollectionSchema>) -> Schema {
    let Some(collection_schema) = collection_schema else {
        return Schema { fields: Vec::new() };
    };

    Schema {
        fields: collection_schema
            .fields
            .iter()
            .map(|field| FieldSchema {
                name: field.name.clone(),
                data_type: field.data_type.clone(),
                nullable: true,
            })
            .collect(),
    }
}

fn column_data_type(name: &str, schema: Option<&CollectionSchema>) -> DataType {
    if is_row_identity_column(name) {
        return DataType::Text;
    }

    let Some(schema) = schema else {
        return DataType::Text;
    };

    if let Some(slot) = crate::sql::projection_slot::ProjectionSlot::parse(name) {
        return slot
            .schema_field(&schema.fields, |field| &field.name)
            .map_or(DataType::Text, |field| field.data_type.clone());
    }

    // "id" is a normal column when the schema declares one (its own type
    // applies), otherwise a bare "id" reference was already rewritten to
    // "_id" before reaching here (see
    // `planner::logical::rewrite_reserved_id_references`), so falling
    // through to "not found in schema" -> Text is unreachable for it, not a
    // silent wrong guess.
    // A relation spelled alike comes before one that differs only in case.
    schema
        .fields
        .iter()
        .find(|field| field.name == name)
        .or_else(|| {
            schema.fields.iter().find(|field| {
                crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|reference| {
                    reference.is_qualified()
                        && crate::sql::ColumnIdentifierPath::parse(&field.name).is_ok_and(
                            |candidate| {
                                candidate.is_qualified()
                                    && candidate.lookup_key() == reference.lookup_key()
                            },
                        )
                })
            })
        })
        .or_else(|| {
            schema.fields.iter().find(|field| {
                crate::sql::ColumnIdentifierPath::reference_matches_stored(name, &field.name)
            })
        })
        .map_or(DataType::Text, |field| field.data_type.clone())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{columns_from_projection, normalize_dml_returning_identity_columns};
    use crate::sql::ast::{FunctionCall, SelectItem};
    use crate::types::DataType;
    use cassie_catalog::{CollectionSchema, FieldMeta};

    #[test]
    fn should_report_count_results_as_bigint() {
        // Arrange
        let projection = vec![SelectItem::Function {
            function: FunctionCall {
                name: "count".to_string(),
                args: vec![],
                ..Default::default()
            },
            alias: None,
        }];

        // Act
        let columns = columns_from_projection(&projection, None, &HashMap::new());

        // Assert
        assert_eq!(columns[0].type_oid, DataType::BigInt.type_oid());
    }

    #[test]
    fn should_describe_a_base_star_without_a_synthetic_identity_column() {
        // Arrange
        let schema = CollectionSchema {
            collection: "items".to_owned(),
            fields: vec![
                FieldMeta {
                    name: "name".to_owned(),
                    data_type: DataType::Text,
                    domain: None,
                    is_indexed: false,
                    boost: None,
                },
                FieldMeta {
                    name: "score".to_owned(),
                    data_type: DataType::Int,
                    domain: None,
                    is_indexed: false,
                    boost: None,
                },
            ],
        };

        // Act
        let columns =
            columns_from_projection(&[SelectItem::Wildcard], Some(&schema), &HashMap::new());

        // Assert
        assert_eq!(
            columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["name", "score"]
        );
    }

    #[test]
    fn should_not_rename_an_explicit_returning_output_called_id() {
        // Arrange
        let mut columns = vec![
            cassie_runtime::ColumnMeta::from_data_type("id", &DataType::Text),
            cassie_runtime::ColumnMeta::from_data_type("value", &DataType::Int),
        ];
        let returning = [
            SelectItem::Expr {
                expr: crate::sql::ast::Expr::Column("value".to_owned()),
                alias: Some("id".to_owned()),
            },
            SelectItem::Wildcard,
        ];

        // Act
        normalize_dml_returning_identity_columns(&mut columns, &returning, false);

        // Assert
        assert_eq!(columns[0].name, "id");
    }
}
