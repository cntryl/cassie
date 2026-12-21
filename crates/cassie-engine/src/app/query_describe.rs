use std::collections::HashMap;

use super::{Cassie, PlanCacheProvenance};
use cassie_runtime::CassieError;

impl Cassie {
    pub(crate) fn describe_parsed_statement(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        self.describe_parsed_statement_with_parameter_oids(parsed, sql_fingerprint, &[])
    }

    pub(crate) fn describe_parsed_statement_with_parameter_oids(
        &self,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        self.describe_parsed_statement_in_session(
            None,
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            false,
        )
    }

    /// # Errors
    /// Returns an error if the session cannot bind or describe the supplied statement.
    pub fn describe_parsed_statement_for_session(
        &self,
        session: &super::CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        self.describe_parsed_statement_in_session(
            Some(session),
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            false,
        )
    }

    /// # Errors
    /// Returns an error if authorization, admission, or statement description fails.
    pub fn describe_pgwire_parsed_statement_for_session(
        &self,
        session: &super::CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        self.describe_parsed_statement_in_session(
            Some(session),
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            true,
        )
    }

    #[doc(hidden)]
    #[must_use]
    pub fn prepared_dml_plan_cache_key_for_session(
        &self,
        session: &super::CassieSession,
        parsed: &crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
    ) -> Option<cassie_runtime::cache::PlanCacheKey> {
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return None;
        }
        let controls = self.runtime.query_controls(std::time::Instant::now());
        if controls.is_canceled() || controls.is_timed_out() {
            return None;
        }
        let search_path = session.search_path();
        let database = session
            .current_database()
            .map(str::to_string)
            .or_else(|| Some(self.default_database.clone()));
        self.dml_plan_cache_key_from_fingerprint(
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            database,
            &search_path,
            session,
        )
    }

    fn describe_parsed_statement_in_session(
        &self,
        session: Option<&super::CassieSession>,
        parsed: crate::sql::ast::ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        wire_output: bool,
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        self.check_storage_statement_admission(&parsed.statement)?;
        if self.check_storage_recovery_required().is_err() {
            return Ok(Vec::new());
        }
        if let Some(session) = session {
            self.ensure_session_database_access(session)?;
        }
        if is_create_table_as(&parsed) {
            return Ok(Vec::new());
        }
        if let crate::sql::ast::QueryStatement::SessionObject(statement) = &parsed.statement {
            return self.describe_session_object(session, statement, wire_output);
        }
        let controls = self.runtime.query_controls(std::time::Instant::now());
        let _publication = self.catalog_publication.read();
        let descriptor_owner = session
            .map(|session| {
                session.command_descriptor_snapshot(&self.publication_catalog, &controls)
            })
            .transpose()?
            .flatten();
        let (mut scoped_cassie, mut can_use_shared_plan_cache) =
            self.catalog_scope_for_session(session);
        let repeatable_catalog_surface = session.is_some_and(|session| {
            session.has_transaction_catalog_snapshot()
                && Self::repeatable_catalog_surface_query(&parsed)
        });
        if let Some(owner) = &descriptor_owner {
            if repeatable_catalog_surface {
                if let Some(session) = session {
                    if let Some(snapshot) = session.transaction_catalog_snapshot() {
                        scoped_cassie.catalog = snapshot.catalog().detached_transaction_snapshot();
                        scoped_cassie.catalog_owner = None;
                        can_use_shared_plan_cache = false;
                    }
                }
            } else {
                scoped_cassie.catalog = owner.catalog().clone();
                can_use_shared_plan_cache = false;
            }
        }
        scoped_cassie.catalog_owner.clone_from(&descriptor_owner);
        let admitted = super::query_parameters::admit_parameter_types(
            &scoped_cassie,
            session,
            &parsed,
            crate::sql::PrivateParameterTypeInput::Wire(parameter_type_oids),
            &controls,
        )?;
        let parameter_type_oids = admitted
            .as_ref()
            .map_or(parameter_type_oids, |types| types.types());
        if let Some(columns) = describe_utility_columns(&parsed) {
            return Ok(columns);
        }

        if controls.is_timed_out() {
            return Err(CassieError::DeadlineExceeded);
        }

        let cache_key = describe_plan_cache_key(
            &scoped_cassie,
            can_use_shared_plan_cache,
            &parsed,
            sql_fingerprint,
            parameter_type_oids,
            session,
        );
        let (physical, provenance) = if let Some(key) = cache_key.clone() {
            scoped_cassie.resolve_physical_plan_with_parameter_oids(
                parsed,
                key,
                session,
                Some(&controls),
                parameter_type_oids,
            )?
        } else {
            (
                scoped_cassie.compile_physical_plan_with_parameter_oids(
                    parsed,
                    session,
                    Some(&controls),
                    parameter_type_oids,
                )?,
                PlanCacheProvenance::Compiled,
            )
        };
        if let Some(session) = session {
            if session.has_transaction_catalog_snapshot() {
                self.validate_repeatable_snapshot_collection_identity(
                    session,
                    &physical.logical.collection,
                )?;
            }
        }

        crate::sql::binder::validate_coalesce_plan(
            &physical.logical,
            &scoped_cassie.catalog,
            &scoped_cassie.binding_context_for_session(session),
            parameter_type_oids,
            false,
        )?;
        crate::sql::binder::validate_boolean_parameter_plan(
            &physical.logical,
            &scoped_cassie.catalog,
            &scoped_cassie.binding_context_for_session(session),
            parameter_type_oids,
        )?;

        let columns = if wire_output {
            scoped_cassie.pgwire_columns_for_plan(
                &physical.logical,
                session,
                parameter_type_oids,
                &controls,
            )?
        } else {
            scoped_cassie.columns_for_plan(&physical.logical, session, parameter_type_oids)
        };
        if let Some(key) = cache_key.as_ref() {
            scoped_cassie.observe_query_plan_usage(key, &physical, &provenance)?;
        }

        Ok(columns)
    }

    fn catalog_scope_for_session(&self, session: Option<&super::CassieSession>) -> (Self, bool) {
        let catalog_overlay = session.and_then(super::CassieSession::transaction_catalog_overlay);
        let catalog_snapshot = session.and_then(super::CassieSession::transaction_catalog_snapshot);
        let mut scoped_cassie = self.clone();
        scoped_cassie.catalog = self.publication_catalog.clone();
        if let Some(catalog) = catalog_overlay.as_ref() {
            scoped_cassie.catalog = catalog.clone();
        } else if let Some(snapshot) = catalog_snapshot.as_ref() {
            scoped_cassie.catalog = session
                .and_then(|session| self.repeatable_catalog_for_statement(session))
                .map_or_else(
                    || snapshot.catalog().detached_transaction_snapshot(),
                    |catalog| catalog,
                );
        }
        (
            scoped_cassie,
            catalog_overlay.is_none() && catalog_snapshot.is_none(),
        )
    }

    pub(super) fn columns_for_plan(
        &self,
        logical: &crate::planner::logical::LogicalPlan,
        session: Option<&super::CassieSession>,
        parameter_type_oids: &[i32],
    ) -> Vec<cassie_runtime::ColumnMeta> {
        let user_functions = if crate::executor::plan_needs_user_functions(logical) {
            self.user_functions_for_session(session)
        } else {
            HashMap::new()
        };
        if let Some(columns) = self.describe_joined_command_columns(logical, &user_functions) {
            return columns;
        }
        let collection_schema = self.describe_collection_schema(logical, &user_functions);
        if let Some(columns) =
            Self::describe_command_columns(logical, collection_schema.as_ref(), &user_functions)
        {
            return columns;
        }
        let wildcard_fields = crate::executor::aggregate::wildcard_fields_for_plan(
            &self.catalog,
            logical,
            &user_functions,
        );
        let mut columns = crate::executor::aggregate::columns_from_projection_with_wildcard(
            &logical.projection,
            collection_schema.as_ref(),
            wildcard_fields.as_deref(),
            &user_functions,
            parameter_type_oids,
        );
        let _ = crate::executor::aggregate::apply_percentile_array_oids_for_query(
            &logical.source,
            &logical.ctes,
            &logical.projection,
            &mut columns,
        );
        crate::executor::aggregate::apply_recursive_cte_record_oids_for_query(
            &logical.source,
            &logical.ctes,
            &logical.projection,
            &mut columns,
        );
        crate::executor::aggregate::apply_void_function_oids(&logical.projection, &mut columns);
        crate::executor::aggregate::apply_pg_type_kind_oid(
            &logical.source,
            &logical.projection,
            &mut columns,
        );
        crate::executor::aggregate::apply_pg_attribute_identity_oid(
            &logical.source,
            &logical.projection,
            &mut columns,
        );
        columns
    }

    /// `RETURNING` columns of `UPDATE ... FROM`, `DELETE ... USING` and `MERGE`,
    /// which resolve against the target joined to its source.
    fn describe_joined_command_columns(
        &self,
        logical: &crate::planner::logical::LogicalPlan,
        user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    ) -> Option<Vec<cassie_runtime::ColumnMeta>> {
        use crate::planner::logical::LogicalCommand;
        let (table, alias, source, aliases, merge, returning) = match logical.command.as_ref()? {
            LogicalCommand::Update(statement) if crate::executor::update_is_joined(statement) => (
                &statement.table,
                statement.alias.as_deref(),
                statement.from.as_ref(),
                statement.returning_aliases.as_ref(),
                false,
                &statement.returning,
            ),
            LogicalCommand::Delete(statement) if crate::executor::delete_is_joined(statement) => (
                &statement.table,
                statement.alias.as_deref(),
                statement.using.as_ref(),
                statement.returning_aliases.as_ref(),
                false,
                &statement.returning,
            ),
            LogicalCommand::Merge(statement) => (
                &statement.table,
                statement.alias.as_deref(),
                Some(&statement.source),
                statement.returning_aliases.as_ref(),
                true,
                &statement.returning,
            ),
            _ => return None,
        };
        if returning.is_empty() {
            return Some(Vec::new());
        }
        let schema = self.catalog.get_schema(table.as_str())?;
        let qualifier = alias.map_or_else(|| crate::catalog::local_name(table), str::to_string);
        let joined = crate::executor::joined_returning_schema(
            &schema,
            &qualifier,
            source.map_or(&[][..], |source| source.fields.as_slice()),
            aliases,
            merge,
        );
        Some(crate::executor::columns_from_projection(
            returning,
            Some(&joined),
            user_functions,
        ))
    }

    fn describe_command_columns(
        logical: &crate::planner::logical::LogicalPlan,
        collection_schema: Option<&cassie_catalog::CollectionSchema>,
        user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    ) -> Option<Vec<cassie_runtime::ColumnMeta>> {
        let returning = match logical.command.as_ref()? {
            crate::planner::logical::LogicalCommand::Insert(statement) => &statement.returning,
            crate::planner::logical::LogicalCommand::Update(statement) => &statement.returning,
            crate::planner::logical::LogicalCommand::Delete(statement) => &statement.returning,
            crate::planner::logical::LogicalCommand::Show(statement) => {
                return Some(crate::executor::show_result_columns(statement));
            }
            crate::planner::logical::LogicalCommand::VerifyProjection(_) => {
                return Some(Self::fixed_result_columns(
                    crate::executor::projection_verification_column_definitions(),
                ));
            }
            crate::planner::logical::LogicalCommand::DiffProjection(_) => {
                return Some(Self::fixed_result_columns(
                    crate::executor::diff_projection_column_definitions(),
                ));
            }
            crate::planner::logical::LogicalCommand::CompareProjection(_) => {
                return Some(Self::fixed_result_columns(
                    crate::executor::compare_projection_column_definitions(),
                ));
            }
            crate::planner::logical::LogicalCommand::PlanRepairProjection(_)
            | crate::planner::logical::LogicalCommand::RepairProjection(_) => {
                return Some(Self::fixed_result_columns(
                    crate::executor::repair_projection_column_definitions(),
                ));
            }
            _ => return Some(Vec::new()),
        };
        if returning.is_empty() {
            return Some(Vec::new());
        }
        Some(crate::executor::columns_from_projection(
            returning,
            collection_schema,
            user_functions,
        ))
    }

    fn fixed_result_columns(
        definitions: impl IntoIterator<Item = (&'static str, crate::types::DataType)>,
    ) -> Vec<cassie_runtime::ColumnMeta> {
        definitions
            .into_iter()
            .map(|(name, data_type)| cassie_runtime::ColumnMeta::from_data_type(name, &data_type))
            .collect()
    }

    fn describe_collection_schema(
        &self,
        logical: &crate::planner::logical::LogicalPlan,
        user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    ) -> Option<cassie_catalog::CollectionSchema> {
        crate::sql::binder::derived_source_schema(
            &logical.source,
            &logical.ctes,
            &self.catalog,
            user_functions,
        )
        .or_else(|| {
            crate::sql::binder::joined_source_schema(
                &logical.source,
                &logical.ctes,
                &self.catalog,
                user_functions,
            )
        })
        .or_else(|| {
            self.catalog
                .get_materialized_projection(&logical.collection)
                .and_then(|projection| projection.materialized)
                .map(|materialized| {
                    cassie_catalog::CollectionSchema::from_type_schema(
                        logical.collection.clone(),
                        &materialized.output_schema,
                    )
                })
        })
        .or_else(|| self.catalog.get_schema(&logical.collection))
        .or_else(|| crate::catalog::schemas::virtual_view(&logical.collection))
        .or_else(|| {
            crate::sql::binder::cte_collection_schema_with_functions(
                &logical.ctes,
                &logical.collection,
                &self.catalog,
                user_functions,
            )
        })
    }
}

fn is_create_table_as(parsed: &crate::sql::ast::ParsedStatement) -> bool {
    matches!(
        &parsed.statement,
        crate::sql::ast::QueryStatement::CreateTable(statement)
            if statement.as_query.is_some()
    )
}

fn describe_plan_cache_key(
    cassie: &Cassie,
    can_use_shared_plan_cache: bool,
    parsed: &crate::sql::ast::ParsedStatement,
    sql_fingerprint: u64,
    parameter_type_oids: &[i32],
    session: Option<&super::CassieSession>,
) -> Option<cassie_runtime::cache::PlanCacheKey> {
    if !can_use_shared_plan_cache {
        return None;
    }
    let search_path = session.map_or_else(
        || vec![crate::catalog::DEFAULT_SCHEMA.to_string()],
        super::CassieSession::search_path,
    );
    let database = session
        .and_then(super::CassieSession::current_database)
        .map(str::to_string);
    if Cassie::is_prepared_dml_statement(&parsed.statement) {
        let session = session?;
        return cassie.dml_plan_cache_key_from_fingerprint(
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            database,
            &search_path,
            session,
        );
    }
    if !matches!(
        &parsed.statement,
        crate::sql::ast::QueryStatement::Select(_)
    ) {
        return None;
    }
    Some(cassie.plan_cache_key_from_fingerprint(
        sql_fingerprint,
        parameter_type_oids,
        cassie_runtime::cache::ExecutionMode::DescribeQuery,
        database,
        &search_path,
    ))
}

fn describe_utility_columns(
    parsed: &crate::sql::ast::ParsedStatement,
) -> Option<Vec<cassie_runtime::ColumnMeta>> {
    match parsed.statement {
        crate::sql::ast::QueryStatement::Explain(_) => {
            Some(vec![cassie_runtime::ColumnMeta::text("QUERY PLAN")])
        }
        crate::sql::ast::QueryStatement::Transaction(_) => Some(Vec::new()),
        _ => None,
    }
}
