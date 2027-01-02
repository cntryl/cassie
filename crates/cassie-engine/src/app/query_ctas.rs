use cassie_runtime::cache::ExecutionMode;
use std::mem::size_of;

use super::{Cassie, CassieSession, QueryStatement, Value};
use crate::sql::ast::{
    CreateTableAsClause, CreateTableStatement, FieldDefinition, IdentifierPath, InsertSource,
    ParsedStatement, QuerySource, SelectStatement, SessionObjectStatement,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

const CTAS_SAVEPOINT_NAME: &str = "cassie_ctas_statement";

impl Cassie {
    pub(super) fn execute_create_table_as_for_operation(
        &self,
        session: &CassieSession,
        statement: &CreateTableStatement,
        raw_sql: &str,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        let Some(as_query) = statement.as_query.as_ref() else {
            return Err(CassieError::Execution(
                "CREATE TABLE AS query is missing".to_string(),
            ));
        };
        let descriptor_owner =
            session.command_descriptor_snapshot(&self.publication_catalog, controls)?;
        let mut scoped = self.clone();
        scoped.catalog_owner.clone_from(&descriptor_owner);
        scoped.metadata_write_catalog = session
            .transaction_catalog_overlay()
            .unwrap_or_else(|| self.publication_catalog.clone());
        scoped.catalog = self.publication_catalog.clone();
        if let Some(owner) = &descriptor_owner {
            scoped.catalog = owner.catalog().clone();
        } else if let Some(catalog) = session.transaction_catalog_overlay() {
            scoped.catalog = catalog;
        }
        let parsed_target = ParsedStatement {
            raw_sql: raw_sql.to_string(),
            statement: QueryStatement::CreateTable(statement.clone()),
        };
        let bound_target = crate::sql::binder::bind_with_context(
            parsed_target,
            &scoped.catalog,
            &scoped.binding_context_for_session(Some(session)),
        )?;
        let QueryStatement::CreateTable(bound_target) = bound_target.statement.statement else {
            return Err(CassieError::Execution(
                "expected a bound CREATE TABLE statement".to_string(),
            ));
        };
        if statement.if_not_exists && scoped.catalog.relation_exists(&bound_target.table) {
            return command_result("CREATE TABLE AS", controls);
        }
        // CALL holds the catalog while its body runs, so the publication of
        // this statement could never start. A procedure stored by an earlier
        // version can still carry such a body.
        if session.inside_procedure_call() {
            return Err(CassieError::Unsupported(
                crate::sql::binder::CTAS_IN_PROCEDURE.to_owned(),
            ));
        }

        let transaction_active = session.is_transaction_active();
        let owns_transaction = !transaction_active;
        let savepoint = transaction_active && !session.is_implicit_transaction();
        if owns_transaction {
            session.begin_transaction_with_modes_for_operation(
                None,
                crate::sql::ast::TransactionModes::default(),
                authority,
            )?;
            #[cfg(test)]
            CassieSession::observe_owned_transaction_start_for_test();
        } else if savepoint {
            session.create_savepoint(CTAS_SAVEPOINT_NAME)?;
        }

        // The nested CREATE TABLE has no AS clause, but its descriptor and
        // input were read from the surrounding catalog. Savepoint rollback
        // must discard this dependency marker together with the output.
        if statement.temporary.is_none() {
            session.mark_untracked_ddl_dependencies();
        }
        let result = scoped.execute_create_table_as_in_transaction(
            session,
            statement,
            as_query,
            parameters,
            mode,
            (controls, authority),
        );
        match result {
            Ok(result) => {
                if owns_transaction {
                    if let Err(error) = scoped.commit_transaction_with_controls(session, controls) {
                        session.rollback_transaction();
                        return Err(error);
                    }
                } else if savepoint {
                    session.release_savepoint(CTAS_SAVEPOINT_NAME)?;
                }
                Ok(result)
            }
            Err(error) => {
                if owns_transaction {
                    session.rollback_transaction();
                } else if savepoint {
                    session.rollback_to_savepoint_for_operation(CTAS_SAVEPOINT_NAME, authority)?;
                    session.release_savepoint(CTAS_SAVEPOINT_NAME)?;
                }
                Err(error)
            }
        }
    }

    fn execute_create_table_as_in_transaction(
        &self,
        session: &CassieSession,
        target: &CreateTableStatement,
        as_query: &CreateTableAsClause,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        let (source_parameters, declared_oids, wire_output) = parameters;
        let columns = self.ctas_columns(session, &as_query.query, declared_oids)?;
        let fields = self.ctas_target_fields(session, as_query, &columns)?;
        let create_table = ParsedStatement {
            raw_sql: format!("CREATE TABLE {}", written_name(&target.table)),
            statement: QueryStatement::CreateTable(CreateTableStatement {
                table: target.table.clone(),
                fields,
                if_not_exists: target.if_not_exists,
                storage_mode: target.storage_mode,
                ignored_parameters: Vec::new(),
                as_query: None,
                like: None,
                temporary: target.temporary,
            }),
        };
        self.execute_nested_create_table(
            session,
            create_table.clone(),
            crate::runtime::sql_fingerprint(&create_table),
            (Vec::new(), &[], wire_output),
            mode,
            (controls, authority),
        )?;
        if !as_query.with_data {
            return command_result("CREATE TABLE AS", controls);
        }
        let row_count = if matches!(
            &as_query.query.statement,
            QueryStatement::SessionObject(SessionObjectStatement::Execute(_))
        ) {
            self.execute_prepared_ctas_rows(
                session,
                target,
                as_query,
                (source_parameters, declared_oids, wire_output),
                mode,
                (controls, authority),
            )?
        } else {
            let insert = self.ctas_insert(session, target, &as_query.query)?;
            let inserted = self.execute_bound_statement_for_operation(
                session,
                insert.clone(),
                crate::runtime::sql_fingerprint(&insert),
                (source_parameters, declared_oids, wire_output),
                mode,
                (controls, authority),
            )?;
            affected_rows(&inserted)
        };

        command_result(&format!("SELECT {row_count}"), controls)
    }

    /// The columns of the query that fills the new table, its function columns
    /// named as `PostgreSQL` names them.
    fn ctas_columns(
        &self,
        session: &CassieSession,
        query: &ParsedStatement,
        declared_oids: &[i32],
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        let (mut named, declared_oids) = match &query.statement {
            QueryStatement::SessionObject(SessionObjectStatement::Execute(execute)) => {
                let prepared = self.prepared_sql_query(session, execute)?;
                // The arguments of `EXECUTE` take the place of its parameters.
                (prepared, [].as_slice())
            }
            _ => (query.clone(), declared_oids),
        };
        crate::sql::binder::name_result_columns(&mut named.statement);
        let fingerprint = crate::runtime::sql_fingerprint(&named);
        self.describe_parsed_statement_for_session(session, named, fingerprint, declared_oids)
    }

    /// The `INSERT` that fills the new table. The text of an `INSERT` does not
    /// read `WITH` or parentheses, so a query goes over as it was parsed.
    fn ctas_insert(
        &self,
        session: &CassieSession,
        target: &CreateTableStatement,
        query: &ParsedStatement,
    ) -> Result<ParsedStatement, CassieError> {
        let name = written_name(&target.table);
        let sql = format!("INSERT INTO {name} {}", query.raw_sql);
        let select = match &query.statement {
            QueryStatement::Select(select) if !is_values_list(select, &query.raw_sql) => select,
            _ => return self.parse_statement_for_session(Some(session), &sql),
        };
        let mut insert = self
            .parse_statement_for_session(Some(session), &format!("INSERT INTO {name} SELECT 1"))?;
        if let QueryStatement::Insert(statement) = &mut insert.statement {
            statement.source = InsertSource::Select(select.clone());
            // As `WITH ... INSERT` does.
            statement.ctes.clone_from(&select.ctes);
        }
        insert.raw_sql = sql;
        Ok(insert)
    }

    fn ctas_target_fields(
        &self,
        session: &CassieSession,
        as_query: &CreateTableAsClause,
        columns: &[cassie_runtime::ColumnMeta],
    ) -> Result<Vec<FieldDefinition>, CassieError> {
        // A column list names the declared columns, not a hidden row identity.
        let hidden = if as_query.column_names.is_empty() {
            Vec::new()
        } else {
            crate::sql::binder::hidden_output_positions(
                &as_query.query,
                &self.catalog,
                &self.binding_context_for_session(Some(session)),
                columns.len(),
            )?
        };
        if as_query.column_names.len() + hidden.len() > columns.len() {
            return Err(CassieError::Planner(format!(
                "CREATE TABLE AS column list has {} names but query returns {} columns",
                as_query.column_names.len(),
                columns.len() - hidden.len()
            )));
        }
        let output_names = columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        // A shorter list names the first columns; the others keep theirs.
        let mut listed = as_query.column_names.iter();
        let names = output_names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                (!hidden.contains(&index))
                    .then(|| listed.next().cloned())
                    .flatten()
                    .unwrap_or_else(|| {
                        if name.is_empty() {
                            format!("column{}", index + 1)
                        } else {
                            name.clone()
                        }
                    })
            })
            .collect::<Vec<_>>();
        crate::sql::binder::validate_unique_output_column_names(&names)?;
        let domains = self.ctas_output_domains(&as_query.query.statement, &output_names);
        columns
            .iter()
            .zip(names)
            .enumerate()
            .map(|(index, (column, name))| {
                let data_type = match domains.get(index).cloned().flatten() {
                    Some(domain) => crate::types::DataType::Domain(domain),
                    None => {
                        let data_type = self
                            .parse_data_type_for_session(Some(session), &column.data_type)
                            .map_err(CassieError::Parse)?;
                        let unbounded_bpchar =
                            matches!(&data_type, crate::types::DataType::Char { length: None })
                                && column.atttypmod == -1;
                        if unbounded_bpchar {
                            data_type
                        } else {
                            crate::sql::binder::stored_type(data_type, column.atttypmod)
                        }
                    }
                };
                Ok(FieldDefinition {
                    name,
                    data_type,
                    constraints: Vec::new(),
                })
            })
            .collect()
    }

    /// Creates the CTAS target inside the statement's own transaction. Unlike a
    /// standalone implicit `CREATE TABLE`, it must not publish or commit: the
    /// enclosing operation owns the transaction and its commit.
    fn execute_nested_create_table(
        &self,
        session: &CassieSession,
        create_table: ParsedStatement,
        fingerprint: u64,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<QueryResult, CassieError> {
        let (controls, authority) = scope;
        self.prepare_transaction_read_view(session, &create_table, controls)?;
        let _publication_read = self.catalog_publication.read();
        self.execute_bound_catalog_scoped_for_operation(
            session,
            create_table,
            fingerprint,
            parameters,
            mode,
            (controls, authority, false),
        )
    }

    fn execute_prepared_ctas_rows(
        &self,
        session: &CassieSession,
        target: &CreateTableStatement,
        as_query: &CreateTableAsClause,
        parameters: (Vec<Value>, &[i32], bool),
        mode: ExecutionMode,
        scope: (&QueryExecutionControls, Option<&super::FailureAuthority>),
    ) -> Result<u64, CassieError> {
        let (controls, authority) = scope;
        let (source_parameters, declared_oids, wire_output) = parameters;
        let query = as_query.query.as_ref().clone();
        let rows = self.execute_bound_statement_for_operation(
            session,
            query.clone(),
            crate::runtime::sql_fingerprint(&query),
            (source_parameters, declared_oids, wire_output),
            mode,
            (controls, authority),
        )?;
        if rows.columns().is_empty() {
            return Err(CassieError::Execution(
                "CREATE TABLE AS EXECUTE returned no columns".to_string(),
            ));
        }
        let placeholders = (1..=rows.columns().len())
            .map(|index| format!("${index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let name = written_name(&target.table);
        let insert_sql = format!("INSERT INTO {name} VALUES ({placeholders})");
        let insert = self.parse_statement_for_session(Some(session), &insert_sql)?;
        let fingerprint = crate::runtime::sql_fingerprint(&insert);
        let mut inserted = 0_u64;
        for row in rows.rows() {
            if row.len() != rows.columns().len() {
                return Err(CassieError::Execution(
                    "CREATE TABLE AS EXECUTE returned a row with the wrong column count"
                        .to_string(),
                ));
            }
            let bytes = row_memory_bytes(row)?;
            let _row_memory = controls.reserve_query_memory(bytes)?;
            self.execute_bound_statement_for_operation(
                session,
                insert.clone(),
                fingerprint,
                (row.clone(), &[], false),
                mode,
                (controls, authority),
            )?;
            inserted = inserted
                .checked_add(1)
                .ok_or_else(|| CassieError::Execution("row count overflow".to_string()))?;
        }
        Ok(inserted)
    }
}

/// The target's name in a statement that Cassie writes itself. A name with a
/// `$` stays quoted, so that a table called `"$1"` is not read as a parameter.
fn written_name(table: &IdentifierPath) -> String {
    if !table.as_str().contains('$') {
        return table.to_string();
    }
    table
        .values()
        .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether `sql` is a bare `VALUES` list, which `INSERT` reads as its rows. One
/// with an order or a limit is a query like any other.
fn is_values_list(select: &SelectStatement, sql: &str) -> bool {
    matches!(select.source, QuerySource::Values { .. })
        && select.ctes.is_empty()
        && select.set.is_none()
        && select.order.is_empty()
        && select.limit.is_none()
        && select.offset.is_none()
        && !sql.starts_with('(')
}

fn command_result(
    command: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, CassieError> {
    let mut result = QueryResult::try_builder(controls)?;
    result.try_set_command(command)?;
    result.finish()
}

fn affected_rows(result: &QueryResult) -> u64 {
    result
        .command()
        .split_whitespace()
        .last()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

fn row_memory_bytes(row: &[Value]) -> Result<usize, CassieError> {
    let inline_bytes = row
        .len()
        .checked_mul(size_of::<Value>())
        .and_then(|bytes| bytes.checked_add(size_of::<Vec<Value>>()))
        .ok_or_else(|| CassieError::Execution("CTAS row size overflow".to_string()))?;
    row.iter().try_fold(inline_bytes, |total, value| {
        cassie_runtime::memory::retained::add(
            total,
            cassie_runtime::memory::retained::value_clone_bytes(value)?,
        )
    })
}
