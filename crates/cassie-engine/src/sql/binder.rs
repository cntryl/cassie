mod array_assignment;
mod array_element_casts;
pub(crate) mod array_outputs;
#[path = "binder/array_subscripts.rs"]
mod array_subscripts;
mod assigned_casts;
pub(crate) mod assignment_casts;
#[path = "binder/bound_checks.rs"]
mod bound_checks;
#[path = "binder/database_commands.rs"]
mod database_commands;
use crate::catalog::CatalogQueryIndexes;
use database_commands::{bind_create_database_statement, bind_drop_database_statement};
mod function_casts;
#[path = "binder/function_validation.rs"]
mod function_validation;
#[path = "binder/graph_key_part.rs"]
mod graph_key_part;
#[path = "binder/graph_table.rs"]
mod graph_table;
#[path = "binder/graph_table_expr.rs"]
mod graph_table_expr;
#[path = "binder/graph_table_scope.rs"]
mod graph_table_scope;
pub(crate) mod oid_arguments;
pub(crate) use graph_table::{
    property_types as graph_table_property_types, resolve_graph,
    tables_read as graph_table_tables_read,
};
mod coalesce_coercion;
mod coalesce_results;
#[path = "binder/grouped_projection.rs"]
mod grouped_projection;
mod grouping_indicator;
#[path = "binder/integer_operators.rs"]
mod integer_operators;
#[path = "binder/json_comparison.rs"]
mod json_comparison;
#[path = "binder/json_containment.rs"]
pub(crate) mod json_containment;
#[path = "binder/json_extract.rs"]
mod json_extract;
#[path = "binder/json_functions.rs"]
mod json_functions;
mod like_predicates;
mod pagination_references;
#[path = "binder/record_sources.rs"]
mod record_sources;
#[cfg(test)]
mod result_coercion;
#[path = "binder/string_operators.rs"]
mod string_operators;
mod symmetric_between;
#[path = "binder/table_functions.rs"]
mod table_functions;
#[path = "binder/unary_numeric.rs"]
pub(crate) mod unary_numeric;
#[path = "binder/values.rs"]
pub(crate) mod values;
#[path = "binder/weighted_paths.rs"]
mod weighted_paths;
pub(crate) use coalesce_results::validate_plan as validate_coalesce_plan;
#[path = "binder/boolean_parameters.rs"]
mod boolean_parameters;
pub(crate) use boolean_parameters::validate_plan as validate_boolean_parameter_plan;
#[path = "binder/boolean_bindings.rs"]
mod boolean_bindings;
#[path = "binder/boolean_contexts.rs"]
mod boolean_contexts;
mod bytea_functions;
mod character_comparison;
#[path = "binder/comments.rs"]
mod comments;
pub(crate) mod common_element;
#[path = "binder/extended_inference.rs"]
mod extended_inference;
mod power_coercion;
pub(crate) use boolean_bindings::bind_boolean_parameters;
use std::collections::{HashMap, HashSet};
use std::mem;

use crate::catalog::{virtual_views, Catalog, IndexMeta};
use crate::embeddings::DistanceMetric;
use crate::search::bm25;
use crate::sql::ast::{
    AlterIndexOperation, AlterIndexStatement, AlterSchemaOperation, AlterSchemaStatement,
    AlterSequenceStatement, AlterTableOperation, AlterTableStatement, BinaryOp,
    CallProcedureStatement, CatalogStatement, CommonTableExpression, CopyStatement,
    CreateDatabaseStatement, CreateFunctionStatement, CreateProcedureStatement,
    CreateSequenceStatement, CreateViewStatement, CteQuery, DatabaseConnectPrivilegeStatement,
    DropDatabaseStatement, DropFunctionStatement, DropIndexStatement, DropProcedureStatement,
    DropSchemaStatement, DropSequenceStatement, DropViewStatement, Expr, FunctionCall,
    InsertSource, ParsedStatement, QuerySource, QueryStatement, ReindexStatement, ReindexTarget,
    RuntimeStatement, SelectItem, SelectSet, SelectStatement, StatementRoute,
};
use crate::types::{DataType, FieldSchema, Schema};
use cassie_catalog::CollectionSchema;
use cassie_runtime::CassieError;

#[derive(Clone)]
struct CteBinding {
    visible: Vec<String>,
    row_fields: Vec<FieldSchema>,
    /// Positions of the row identities that a `*` passed on as `id`.
    identities: Vec<usize>,
}

#[path = "binder/inner_qualifiers.rs"]
mod inner_qualifiers;
#[path = "binder/references.rs"]
mod references;
#[path = "binder/scope.rs"]
mod scope;
use scope::CteScope;
#[path = "binder/column_list.rs"]
mod column_list;
#[path = "binder/cte_field_types.rs"]
mod cte_field_types;
#[path = "binder/identity_origin.rs"]
mod identity_origin;
#[path = "binder/initial.rs"]
mod initial;
#[path = "binder/outer_refs.rs"]
mod outer_refs;
pub(crate) use outer_refs::{bind_arguments, qualify_function_body, typed_outer_refs, ARGUMENT_ID};
#[path = "binder/quoted_relations.rs"]
mod quoted_relations;
#[path = "binder/stored_definitions.rs"]
mod stored_definitions;
pub use initial::{bind, bind_with_context};
pub(crate) use initial::{bind_initial_with_controls, bind_initial_with_declared_types};
pub(crate) use stored_definitions::{check_projection, is_older_definition_refusal};

#[path = "binder/case_unify.rs"]
mod case_unify;
pub(crate) mod clauses;
mod enum_literals;
mod network_literals;
mod rollup_statements;
mod session_constants;
mod session_dependence;
mod temporal_arrays;
mod temporal_comparison;
mod text_assignment;
mod typed_constants;
#[path = "binder/unknown_coercion.rs"]
mod unknown_coercion;
pub(crate) use case_unify::coerce_parameterized_boolean_case_results;
use rollup_statements::{
    bind_drop_retention_policy_statement, bind_drop_rollup_statement, bind_refresh_rollup_statement,
};
pub(crate) use session_constants::{contains_session_constant, fix_session_constants};
#[path = "binder/commands.rs"]
mod commands;
#[path = "binder/conditional_bindings.rs"]
mod conditional_bindings;
#[path = "binder/source_bindings.rs"]
mod source_bindings;
pub(crate) use source_bindings::coerce_statement as bind_generated_source_inputs;
#[path = "binder/conditional_types.rs"]
mod conditional_types;
#[path = "binder/context.rs"]
mod context;
#[path = "binder/inference.rs"]
mod inference;
mod window_aggregates;
#[path = "binder/window_types.rs"]
mod window_types;
pub(crate) use window_types::infer_window_return_type;
#[path = "binder/numeric_outputs.rs"]
mod numeric_outputs;
pub(crate) use numeric_outputs::infer_plan_output_contract;
#[path = "binder/alias_admission.rs"]
mod alias_admission;
#[path = "binder/aliases.rs"]
mod aliases;
#[path = "binder/cte_bodies.rs"]
pub(crate) mod cte_bodies;
#[path = "binder/json_predicates.rs"]
mod json_predicates;
#[path = "binder/nested_qualifiers.rs"]
mod nested_qualifiers;
#[path = "binder/own_qualifier.rs"]
mod own_qualifier;
#[path = "binder/projections.rs"]
mod projections;
#[path = "binder/recursive.rs"]
mod recursive;
mod routine_replace;
#[path = "binder/routines.rs"]
mod routines;
#[path = "binder/schema.rs"]
mod schema;
#[path = "binder/schema_sequences.rs"]
mod schema_sequences;
#[path = "binder/sequence_relations.rs"]
mod sequence_relations;
pub(crate) use sequence_relations::sequence_named;
#[path = "binder/vector_dependencies.rs"]
mod vector_dependencies;
#[path = "binder/whole_row.rs"]
mod whole_row;
#[path = "binder/with_reach.rs"]
mod with_reach;
pub(crate) use vector_dependencies::{data_type_uses_vector, select_uses_vector_extension};
pub(crate) use with_reach::prepared as with_queries_given;
#[path = "binder/view_dependencies.rs"]
mod view_dependencies;
pub(crate) use view_dependencies::{select_referenced_graphs, select_referenced_relations};
#[path = "binder/order_positions.rs"]
mod order_positions;
#[path = "binder/output_names.rs"]
mod output_names;
pub(crate) use output_names::{name_table_columns, relation_schema, stored_type};
#[path = "binder/search_field_case.rs"]
mod search_field_case;
#[path = "binder/select.rs"]
mod select;
#[path = "binder/set_width.rs"]
mod set_width;
#[path = "binder/source_schema.rs"]
mod source_schema;
#[path = "binder/subquery_types.rs"]
mod subquery_types;
pub(crate) use subquery_types::typed_before_binding;
#[path = "binder/validation.rs"]
mod validation;
#[path = "binder/wildcard.rs"]
mod wildcard;

use cassie_binder::BindingContext;
pub(crate) use column_list::{has_star, hidden_output_positions, written_ctes, written_list};
pub(crate) use commands::validate_retention_definition;
use commands::{
    bind_alter_retention_policy, bind_create_retention_policy, bind_create_rollup, bind_delete,
    bind_enforce_retention_policy, bind_insert, bind_update, prepare_write_names,
};
use comments::bind_comment_on;
pub(crate) use context::effective_search_path;
pub(crate) use context::normalize_database_name;
pub(crate) use context::normalize_new_relation_name;
pub(crate) use context::normalize_new_relation_path;
pub(crate) use context::normalize_relation_name;
pub(crate) use context::resolve_existing_name;
pub use context::resolve_relation_name;
pub(crate) use context::resolve_relation_path;
use context::resolve_schema_name;
pub(crate) use identity_origin::passes_no_identity;
pub(crate) use inference::cte_collection_schema_with_functions;
pub(crate) use inference::infer_projection_expr_type;
#[doc(hidden)]
pub use inference::VECTOR_PARAMETER_TYPE_OID;
pub use inference::{cte_collection_schema, infer_select_schema, infer_select_schema_with_context};
pub(crate) use inference::{infer_expr_type, integer_literal_type, known_expr_type};
use projections::bind_projection_route;
use recursive::bind_recursive_cte_query;
use routines::{
    bind_call_procedure, bind_create_function, bind_create_procedure, bind_drop_function,
    bind_drop_procedure,
};

pub(crate) use schema::{
    assigned_column, existing_index_skip, retype_check_bounds, unique_index_without_keys,
    unique_keys_of_another_form, IndexDefinition,
};

pub(crate) fn is_hidden_window_helper(item: &crate::sql::ast::SelectItem) -> bool {
    matches!(
        item,
        crate::sql::ast::SelectItem::WindowFunction {
            alias: Some(alias),
            ..
        } if alias.starts_with('\0') && alias.contains("cassie_window_value_")
    )
}
pub(crate) use routines::{missing_procedure, missing_routine, CTAS_IN_PROCEDURE};
use schema::{
    bind_alter_schema, bind_alter_table, bind_create_index, bind_create_table, bind_create_view,
    bind_drop_index, bind_drop_schema, bind_drop_table, bind_drop_view,
};
pub(crate) use schema::{validate_and_rename_view_schema, validate_unique_output_column_names};
use schema_sequences::{bind_create_sequence, bind_drop_sequence};
use select::bind_select;
pub(crate) use source_schema::{
    derived_source_schema, derived_source_schema_with_parameters, joined_source_schema,
};
use validation::{
    collect_expr, collect_item, collect_projection_aliases, qualified_fields,
    recursive_cte_reference_count, recursive_cte_references_self, select_contains_parameters,
    validate_expression, validate_expression_in_scope, validate_expression_operand_families,
    validate_expression_references, validate_function_calls, validate_functions,
    validate_order_by_references, validate_projection_references, validate_select_operand_families,
};

pub(crate) fn collect_functions(
    statement: &crate::sql::ast::SelectStatement,
    functions: &mut Vec<crate::sql::ast::FunctionCall>,
) {
    validation::collect_functions(statement, functions);
}
pub(crate) use wildcard::{
    cte_row_fields, source_row_fields, star_row_fields, wildcard_output_fields_and_identity,
    wildcard_output_shape_with_parameters,
};

#[must_use]
pub fn parameter_data_type_for_oid(oid: i32) -> Option<DataType> {
    inference::data_type_for_parameter_oid(oid)
}

pub(crate) fn parameter_data_type_for_oid_in_database(
    oid: i32,
    catalog: &Catalog,
    database: &str,
) -> Option<DataType> {
    let vector_oid = crate::catalog::object_identity::type_oid_for_database(
        catalog,
        database,
        &DataType::Vector(None),
    );
    if vector_oid.is_some_and(|vector_oid| i64::from(oid) == vector_oid) {
        return Some(DataType::Vector(None));
    }
    if let Some(composite) = u32::try_from(oid)
        .ok()
        .and_then(|oid| catalog.get_composite_type_by_oid(oid))
        .filter(|composite| composite.database.eq_ignore_ascii_case(database))
    {
        return Some(DataType::Composite(composite.descriptor()));
    }
    if let Some(composite) = u32::try_from(oid)
        .ok()
        .and_then(|oid| catalog.get_composite_type_by_array_oid(oid))
        .filter(|composite| composite.database.eq_ignore_ascii_case(database))
    {
        return Some(DataType::Array(Box::new(DataType::Composite(
            composite.descriptor(),
        ))));
    }
    if let Some(domain) = u32::try_from(oid)
        .ok()
        .and_then(|oid| catalog.get_domain_type_by_oid(oid))
        .filter(|domain| domain.database.eq_ignore_ascii_case(database))
    {
        return Some(domain.base);
    }
    if let Some(enum_type) = catalog.enum_parameter_type(oid, database) {
        return Some(enum_type);
    }
    parameter_data_type_for_oid(oid)
}

/// Replace the active database's vector wire OID with a private marker for
/// context-free expression inference. Callers retain their original wire OIDs
/// separately for protocol descriptions and result metadata.
pub(crate) fn normalize_parameter_type_oids_for_database(
    oids: &mut [i32],
    catalog: &Catalog,
    database: &str,
) {
    let Some(vector_oid) = crate::catalog::object_identity::type_oid_for_database(
        catalog,
        database,
        &DataType::Vector(None),
    ) else {
        return;
    };
    for oid in oids {
        if i64::from(*oid) == vector_oid {
            *oid = inference::VECTOR_PARAMETER_TYPE_OID;
        }
    }
}

#[derive(Debug, Clone)]
pub struct BoundStatement {
    pub statement: ParsedStatement,
    pub indexes: Vec<IndexMeta>,
}

fn bound_indexes(
    statement: &ParsedStatement,
    catalog: &Catalog,
) -> Result<Vec<IndexMeta>, CassieError> {
    let Some(collection) = bound_statement_collection(statement) else {
        return Ok(Vec::new());
    };
    let indexes = catalog.list_query_indexes(&collection);
    for index in indexes.iter() {
        crate::sql::definition_guard::index(index)?;
    }
    Ok(indexes.to_vec())
}

fn bound_statement_collection(statement: &ParsedStatement) -> Option<String> {
    match &statement.statement {
        QueryStatement::Select(select) => source_collection(&select.source),
        QueryStatement::Explain(statement) => bound_statement_collection(&statement.statement),
        _ => None,
    }
}

fn source_collection(source: &QuerySource) -> Option<String> {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_collection(source)
        }
        QuerySource::Collection(collection) => Some(collection.to_string()),
        QuerySource::Subquery { select, .. } => source_collection(&select.source),
        QuerySource::Join { left, .. } => source_collection(left),
        QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => None,
    }
}

/// Binds a subquery statement whose relation names may refer to CTEs of the
/// enclosing statement. `outer_ctes` maps each visible CTE name (lower case)
/// to its output column names; `outer_fields` names the enclosing row's
/// columns a correlated subquery may reference.
///
/// # Errors
///
/// Returns an error when validation fails.
pub(crate) fn bind_with_outer_ctes(
    statement: ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    outer_ctes: &HashMap<String, Vec<FieldSchema>>,
    outer_fields: &HashSet<String>,
) -> Result<BoundStatement, CassieError> {
    let outer_ctes = outer_ctes
        .iter()
        .map(|(name, fields)| {
            (
                name.clone(),
                CteBinding {
                    visible: fields.iter().map(|field| field.name.clone()).collect(),
                    row_fields: fields.clone(),
                    identities: Vec::new(),
                },
            )
        })
        .collect();
    let statement = match statement.statement {
        QueryStatement::Select(select) if !outer_fields.is_empty() => {
            // A correlated subquery also sees the enclosing row's columns.
            let select = select::bind_select_with_lateral_fields(
                *select,
                catalog,
                &outer_ctes,
                outer_fields,
                context,
            )?;
            parsed_statement(&statement.raw_sql, QueryStatement::Select(Box::new(select)))
        }
        other => bind_statement(
            ParsedStatement {
                raw_sql: statement.raw_sql,
                statement: other,
            },
            catalog,
            &outer_ctes,
            context,
        )?,
    };
    let indexes = bound_indexes(&statement, catalog)?;
    Ok(BoundStatement { statement, indexes })
}

fn bind_statement(
    statement: ParsedStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    let raw_sql = statement.raw_sql.clone();
    match statement.statement.into_route() {
        StatementRoute::Runtime(statement) => {
            bind_runtime_route(*statement, catalog, outer_scope, &raw_sql, context)
        }
        StatementRoute::Catalog(statement) => bind_catalog_route(
            statement,
            catalog,
            &raw_sql,
            context,
            outer_scope.controls(),
        ),
        StatementRoute::Projection(statement) => {
            bind_projection_route(statement, catalog, &raw_sql, context)
        }
        StatementRoute::Retention(statement) => {
            bind_retention_route(statement, catalog, &raw_sql, context)
        }
    }
}

fn bind_runtime_route(
    statement: RuntimeStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    raw_sql: &str,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    match statement {
        RuntimeStatement::Select(select) => {
            bind_select_statement(*select, catalog, outer_scope, raw_sql, context)
        }
        RuntimeStatement::Explain(statement) => {
            bind_explain_statement(statement, catalog, outer_scope, raw_sql, context)
        }
        RuntimeStatement::Show(statement) => Ok(bind_show_statement(statement, raw_sql)),
        RuntimeStatement::Set(statement) => Ok(bind_set_statement(statement, raw_sql)),
        RuntimeStatement::Copy(statement) => bind_catalog_statement(
            raw_sql,
            bind_copy(statement, catalog, context),
            QueryStatement::Copy,
        ),
        RuntimeStatement::Insert(statement) => bind_catalog_statement(
            raw_sql,
            cte_bodies::insert(statement, catalog, context),
            QueryStatement::Insert,
        ),
        RuntimeStatement::Update(statement) => bind_catalog_statement(
            raw_sql,
            cte_bodies::update(statement, catalog, context),
            QueryStatement::Update,
        ),
        RuntimeStatement::Delete(statement) => bind_catalog_statement(
            raw_sql,
            cte_bodies::delete(statement, catalog, context),
            QueryStatement::Delete,
        ),
        RuntimeStatement::Truncate(statement) => bind_catalog_statement(
            raw_sql,
            commands::bind_truncate(statement, catalog, context),
            QueryStatement::Truncate,
        ),
        RuntimeStatement::Merge(statement) => bind_catalog_statement(
            raw_sql,
            cte_bodies::merge(*statement, catalog, context).map(Box::new),
            QueryStatement::Merge,
        ),
        RuntimeStatement::Transaction(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::Transaction(statement),
        )),
        RuntimeStatement::SessionObject(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::SessionObject(statement),
        )),
    }
}

fn bind_catalog_route(
    statement: CatalogStatement,
    catalog: &Catalog,
    raw_sql: &str,
    context: &BindingContext,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ParsedStatement, CassieError> {
    match statement {
        CatalogStatement::CommentOn(statement) => bind_catalog_statement(
            raw_sql,
            bind_comment_on(statement, catalog, context),
            QueryStatement::CommentOn,
        ),
        CatalogStatement::CreateFunction(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::DropFunction(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::CreateProcedure(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::DropProcedure(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::CallProcedure(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::CreateIndex(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::DropIndex(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::AlterIndex(statement) => bind_catalog_routine_or_index_route(
            raw_sql,
            catalog,
            statement.into(),
            context,
            controls,
        ),
        CatalogStatement::Reindex(statement) => bind_catalog_statement(
            raw_sql,
            schema::bind_reindex(statement, catalog, context),
            QueryStatement::Reindex,
        ),
        CatalogStatement::Extension(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::Extension(statement),
        )),
        CatalogStatement::Type(statement) => {
            Ok(parsed_statement(raw_sql, QueryStatement::Type(statement)))
        }
        // Names, keys and endpoint types are validated against the catalog
        // when the definition executes, so it stays atomic with publication.
        CatalogStatement::PropertyGraph(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::PropertyGraph(statement),
        )),
        statement => bind_catalog_definition_route(statement, catalog, raw_sql, context),
    }
}

fn bind_catalog_definition_route(
    statement: CatalogStatement,
    catalog: &Catalog,
    raw_sql: &str,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    match statement {
        CatalogStatement::CreateTable(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_table(statement, catalog, context),
            QueryStatement::CreateTable,
        ),
        CatalogStatement::DropTable(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_table(statement, catalog, context),
            QueryStatement::DropTable,
        ),
        CatalogStatement::AlterTable(statement) => bind_catalog_statement(
            raw_sql,
            bind_alter_table(statement, catalog, context),
            QueryStatement::AlterTable,
        ),
        CatalogStatement::CreateSequence(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_sequence(statement, catalog, context),
            QueryStatement::CreateSequence,
        ),
        CatalogStatement::DropSequence(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_sequence(statement, catalog, context),
            QueryStatement::DropSequence,
        ),
        CatalogStatement::AlterSequence(statement) => bind_catalog_statement(
            raw_sql,
            schema_sequences::bind_alter_sequence(statement, catalog, context),
            QueryStatement::AlterSequence,
        ),
        CatalogStatement::CreateDatabase(statement) => {
            bind_create_database_statement(statement, catalog, raw_sql)
        }
        CatalogStatement::DropDatabase(statement) => {
            bind_drop_database_statement(statement, catalog, raw_sql)
        }
        CatalogStatement::CreateSchema(statement) => bind_catalog_statement(
            raw_sql,
            schema::bind_create_schema(statement, catalog, context),
            QueryStatement::CreateSchema,
        ),
        CatalogStatement::DropSchema(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_schema(statement, catalog, context),
            QueryStatement::DropSchema,
        ),
        CatalogStatement::AlterSchema(statement) => bind_catalog_statement(
            raw_sql,
            bind_alter_schema(statement, catalog, context),
            QueryStatement::AlterSchema,
        ),
        CatalogStatement::CreateView(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_view(statement, catalog, context),
            QueryStatement::CreateView,
        ),
        CatalogStatement::DropView(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_view(statement, catalog, context),
            QueryStatement::DropView,
        ),
        CatalogStatement::CreateRole(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::CreateRole(statement),
        )),
        CatalogStatement::AlterRole(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::AlterRole(statement),
        )),
        CatalogStatement::DropRole(statement) => Ok(parsed_statement(
            raw_sql,
            QueryStatement::DropRole(statement),
        )),
        CatalogStatement::GrantDatabaseConnect(statement) => {
            Ok(bind_database_connect_route(raw_sql, statement, true))
        }
        CatalogStatement::RevokeDatabaseConnect(statement) => {
            Ok(bind_database_connect_route(raw_sql, statement, false))
        }
        CatalogStatement::CreateFunction(_)
        | CatalogStatement::CommentOn(_)
        | CatalogStatement::DropFunction(_)
        | CatalogStatement::CreateProcedure(_)
        | CatalogStatement::DropProcedure(_)
        | CatalogStatement::CallProcedure(_)
        | CatalogStatement::CreateIndex(_)
        | CatalogStatement::DropIndex(_)
        | CatalogStatement::AlterIndex(_)
        | CatalogStatement::Extension(_)
        | CatalogStatement::Type(_)
        | CatalogStatement::PropertyGraph(_)
        | CatalogStatement::Reindex(_) => unreachable!("routine and index routes are extracted"),
    }
}

fn bind_database_connect_route(
    raw_sql: &str,
    statement: DatabaseConnectPrivilegeStatement,
    grant: bool,
) -> ParsedStatement {
    if grant {
        parsed_statement(raw_sql, QueryStatement::GrantDatabaseConnect(statement))
    } else {
        parsed_statement(raw_sql, QueryStatement::RevokeDatabaseConnect(statement))
    }
}

fn bind_catalog_routine_or_index_route(
    raw_sql: &str,
    catalog: &Catalog,
    statement: CatalogRoutineOrIndexStatement,
    context: &BindingContext,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ParsedStatement, CassieError> {
    match statement {
        CatalogRoutineOrIndexStatement::CreateFunction(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_function(statement, catalog, context),
            QueryStatement::CreateFunction,
        ),
        CatalogRoutineOrIndexStatement::DropFunction(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_function(statement, catalog, context),
            QueryStatement::DropFunction,
        ),
        CatalogRoutineOrIndexStatement::CreateProcedure(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_procedure(statement, catalog, context),
            QueryStatement::CreateProcedure,
        ),
        CatalogRoutineOrIndexStatement::DropProcedure(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_procedure(statement, catalog, context),
            QueryStatement::DropProcedure,
        ),
        CatalogRoutineOrIndexStatement::CallProcedure(statement) => bind_catalog_statement(
            raw_sql,
            bind_call_procedure(statement, catalog, context),
            QueryStatement::CallProcedure,
        ),
        CatalogRoutineOrIndexStatement::CreateIndex(statement) => bind_catalog_statement(
            raw_sql,
            bind_create_index(statement, catalog, context, controls),
            QueryStatement::CreateIndex,
        ),
        CatalogRoutineOrIndexStatement::DropIndex(statement) => bind_catalog_statement(
            raw_sql,
            bind_drop_index(statement, catalog, context),
            QueryStatement::DropIndex,
        ),
        CatalogRoutineOrIndexStatement::AlterIndex(statement) => bind_catalog_statement(
            raw_sql,
            schema::bind_alter_index(statement, catalog, context),
            QueryStatement::AlterIndex,
        ),
    }
}

enum CatalogRoutineOrIndexStatement {
    CreateFunction(CreateFunctionStatement),
    DropFunction(DropFunctionStatement),
    CreateProcedure(CreateProcedureStatement),
    DropProcedure(DropProcedureStatement),
    CallProcedure(CallProcedureStatement),
    CreateIndex(crate::sql::ast::CreateIndexStatement),
    DropIndex(DropIndexStatement),
    AlterIndex(crate::sql::ast::AlterIndexStatement),
}

impl From<CreateFunctionStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: CreateFunctionStatement) -> Self {
        Self::CreateFunction(statement)
    }
}

impl From<DropFunctionStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: DropFunctionStatement) -> Self {
        Self::DropFunction(statement)
    }
}

impl From<CreateProcedureStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: CreateProcedureStatement) -> Self {
        Self::CreateProcedure(statement)
    }
}

impl From<DropProcedureStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: DropProcedureStatement) -> Self {
        Self::DropProcedure(statement)
    }
}

impl From<CallProcedureStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: CallProcedureStatement) -> Self {
        Self::CallProcedure(statement)
    }
}

impl From<crate::sql::ast::CreateIndexStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: crate::sql::ast::CreateIndexStatement) -> Self {
        Self::CreateIndex(statement)
    }
}

impl From<DropIndexStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: DropIndexStatement) -> Self {
        Self::DropIndex(statement)
    }
}

impl From<crate::sql::ast::AlterIndexStatement> for CatalogRoutineOrIndexStatement {
    fn from(statement: crate::sql::ast::AlterIndexStatement) -> Self {
        Self::AlterIndex(statement)
    }
}

fn bind_retention_route(
    statement: crate::sql::ast::RetentionStatement,
    catalog: &Catalog,
    raw_sql: &str,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    match statement {
        crate::sql::ast::RetentionStatement::CreateRetentionPolicy(statement) => {
            bind_catalog_statement(
                raw_sql,
                bind_create_retention_policy(statement, catalog, context),
                QueryStatement::CreateRetentionPolicy,
            )
        }
        crate::sql::ast::RetentionStatement::AlterRetentionPolicy(statement) => {
            bind_catalog_statement(
                raw_sql,
                bind_alter_retention_policy(statement, catalog, context),
                QueryStatement::AlterRetentionPolicy,
            )
        }
        crate::sql::ast::RetentionStatement::DropRetentionPolicy(statement) => {
            bind_drop_retention_policy_statement(statement, catalog, raw_sql, context)
        }
        crate::sql::ast::RetentionStatement::EnforceRetentionPolicy(statement) => {
            bind_catalog_statement(
                raw_sql,
                bind_enforce_retention_policy(statement, catalog, context),
                QueryStatement::EnforceRetentionPolicy,
            )
        }
    }
}

fn bind_select_statement(
    select: SelectStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    raw_sql: &str,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    let select = bind_select(select, catalog, outer_scope, context)?;
    Ok(parsed_statement(
        raw_sql,
        QueryStatement::Select(Box::new(select)),
    ))
}

fn bind_explain_statement(
    statement: crate::sql::ast::ExplainStatement,
    catalog: &Catalog,
    outer_scope: &CteScope<'_>,
    raw_sql: &str,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    let inner = bind_statement(*statement.statement, catalog, outer_scope, context)?;
    Ok(parsed_statement(
        raw_sql,
        QueryStatement::Explain(crate::sql::ast::ExplainStatement {
            analyze: statement.analyze,
            statement: Box::new(inner),
        }),
    ))
}

fn bind_show_statement(
    statement: crate::sql::ast::ShowStatement,
    raw_sql: &str,
) -> ParsedStatement {
    let mut statement = statement;
    statement.variable = statement.variable.trim().to_string();
    parsed_statement(raw_sql, QueryStatement::Show(statement))
}

fn bind_set_statement(statement: crate::sql::ast::SetStatement, raw_sql: &str) -> ParsedStatement {
    let mut statement = statement;
    statement.variable = statement.variable.trim().to_string();
    statement.value = statement.value.map(|value| value.trim().to_string());
    parsed_statement(raw_sql, QueryStatement::Set(statement))
}

fn parsed_statement(raw_sql: &str, statement: QueryStatement) -> ParsedStatement {
    ParsedStatement {
        raw_sql: raw_sql.to_string(),
        statement,
    }
}

fn bind_catalog_statement<T>(
    raw_sql: &str,
    statement: Result<T, CassieError>,
    bind: impl FnOnce(T) -> QueryStatement,
) -> Result<ParsedStatement, CassieError> {
    statement.map(|statement| parsed_statement(raw_sql, bind(statement)))
}

fn bind_copy(
    mut statement: CopyStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<CopyStatement, CassieError> {
    statement.table = resolve_relation_name(statement.table.trim(), catalog, context)?;
    if statement.table.is_empty() {
        return Err(CassieError::Planner("COPY requires a target table".into()));
    }
    let schema = catalog.get_schema(&statement.table).ok_or_else(|| {
        CassieError::Planner(format!("collection '{}' not found", statement.table))
    })?;

    if statement.columns.is_empty() {
        return Ok(statement);
    }

    for column in &mut statement.columns {
        *column = column.trim().to_string();
        if column.is_empty() {
            return Err(CassieError::Planner(
                "COPY column list cannot include empty columns".into(),
            ));
        }
        if crate::types::row_identity::is_identity_reference(column, schema.declares_id()) {
            continue;
        }
        if let Some(field) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::reference_matches_stored(column, &field.name)
        }) {
            column.clone_from(&field.name);
            continue;
        }
        return Err(CassieError::Planner(format!(
            "COPY target column '{column}' does not exist in '{}'",
            statement.table
        )));
    }

    Ok(statement)
}

#[cfg(test)]
#[path = "binder/graph_table_tests.rs"]
mod graph_table_tests;
