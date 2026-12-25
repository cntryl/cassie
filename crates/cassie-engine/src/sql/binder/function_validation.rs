//! Builtin and SQL routine validation before planning evaluates constants.
use super::{Catalog, FunctionCall};
use cassie_runtime::CassieError;

/// `expands` tells that the calls return rows where they stand.
pub(super) fn validate_function_calls(
    functions: Vec<FunctionCall>,
    expands: bool,
    catalog: &Catalog,
    context: &super::BindingContext,
) -> Result<(), CassieError> {
    let user_functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );

    for function in functions {
        if function
            .name
            .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION)
            || crate::sql::ast::is_record_syntax_function(&function.name)
        {
            continue;
        }
        if !expands && crate::sql::table_sources::is_generated(&function.name) {
            return Err(CassieError::Unsupported(
                "set-returning functions are selected only as FROM sources".into(),
            ));
        }
        if crate::sql::functions::is_catalog_table(&function.name) {
            return Err(CassieError::Unsupported(
                "record-valued table-function projection remains pending under #793/#817; use FROM"
                    .into(),
            ));
        }
        if function.name.eq_ignore_ascii_case("cast") {
            if function.args.len() != 2 {
                return Err(CassieError::Planner(format!(
                    "function '{}' expects 2 args",
                    function.name
                )));
            }
            continue;
        }
        let lookup = function.name.to_ascii_lowercase();
        if let Some(metadata) = user_functions.get(&lookup).filter(|metadata| {
            function.args.len() == metadata.args.len()
                && !crate::sql::functions::has_distinct_builtin_arity(
                    &function.name,
                    function.args.len(),
                    metadata.args.len(),
                )
        }) {
            crate::sql::definition_guard::legacy_expression_sql(&metadata.body)?;
            super::stored_definitions::check_function(metadata, catalog, context)?;
            continue;
        }
        if validate_pgcrypto_digest_call(&function, catalog, context)? {
            continue;
        }
        if validate_builtin(&function)? {
            continue;
        }
        if crate::sql::functions::primitive_casts::candidate(&function).is_some()
            || crate::types::extended::operations::is_function_name(&function.name)
            || crate::sql::functions::hashing::is_hash_function(&function.name)
        {
            continue;
        }
        if crate::sql::functions::is_server_file_helper(&function.name) {
            return Err(crate::sql::functions::reject_server_file_access());
        }
        if crate::sql::functions::is_server_control_helper(&function.name) {
            return Err(crate::sql::functions::reject_server_control());
        }
        let Some(metadata) = user_functions.get(&lookup) else {
            if crate::sql::functions::is_window_only(&function.name) {
                return Err(cassie_runtime::DiagnosticError::new(
                    "42809",
                    format!("window function {} requires an OVER clause", function.name),
                )
                .into());
            }
            return Err(CassieError::Planner(format!(
                "unsupported function '{}'",
                function.name
            )));
        };
        if function.args.len() != metadata.args.len() {
            return Err(CassieError::Planner(format!(
                "function '{}' expects {}, got {}",
                function.name,
                metadata.args.len(),
                function.args.len()
            )));
        }
        crate::sql::definition_guard::legacy_expression_sql(&metadata.body)?;
        super::stored_definitions::check_function(metadata, catalog, context)?;
    }

    Ok(())
}

fn validate_builtin(function: &FunctionCall) -> Result<bool, CassieError> {
    let Some(metadata) = crate::sql::functions::function(&function.name) else {
        return Ok(false);
    };
    if metadata.bypass_arity_validation {
        return Ok(true);
    }
    if !metadata.arity.matches(function.args.len()) {
        return Err(CassieError::Planner(format!(
            "function '{}' expects {}, got {}",
            function.name,
            metadata.arity.describe(),
            function.args.len()
        )));
    }
    if metadata.id == crate::sql::functions::FunctionId::PgColumnSize {
        crate::sql::functions::datum_size_kind(&function.args[0])?;
    }
    Ok(true)
}

fn validate_pgcrypto_digest_call(
    function: &FunctionCall,
    catalog: &Catalog,
    context: &super::BindingContext,
) -> Result<bool, CassieError> {
    let is_digest = crate::catalog::parse_name(&function.name).is_ok_and(|parsed| {
        matches!(
            parsed,
            crate::catalog::ParsedName::Unqualified(name)
                | crate::catalog::ParsedName::SchemaQualified { name, .. }
                | crate::catalog::ParsedName::DatabaseQualified { name, .. }
                if name.eq_ignore_ascii_case("digest")
        )
    });
    if !is_digest {
        return Ok(false);
    }
    if catalog
        .resolve_pgcrypto_digest(&context.database, &function.name, &context.search_path)
        .is_none()
    {
        return Err(cassie_runtime::DiagnosticError::new(
            "42883",
            format!("function {} does not exist", function.name),
        )
        .into());
    }
    if function.args.len() != 2 {
        return Err(cassie_runtime::DiagnosticError::new(
            "42883",
            format!("function {} expects 2 arguments", function.name),
        )
        .into());
    }
    Ok(true)
}
