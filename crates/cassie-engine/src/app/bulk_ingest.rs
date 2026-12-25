use cassie_storage::adapter::QueryStorageRequest;
use std::collections::BTreeSet;
use std::time::Instant;

use super::{Cassie, CassieSession, StatementMutationBatch, Uuid};
use crate::sql::ast::{CopyFormat, CopyStatement};
use crate::types::DataType;
use cassie_catalog::FieldMeta;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

#[path = "bulk_ingest/memory.rs"]
mod memory;
#[cfg(test)]
#[path = "bulk_ingest/pressure_tests.rs"]
mod pressure_tests;
#[path = "bulk_ingest/row.rs"]
mod row;
use row::{convert_copy_row, CopyInputRow, CopyRowOutcome};

const COPY_NULL: &str = "\\N";

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CopyCsvOptions<'a> {
    #[doc(hidden)]
    pub delimiter: char,
    #[doc(hidden)]
    pub quote: char,
    #[doc(hidden)]
    pub escape: char,
    #[doc(hidden)]
    pub null_marker: &'a str,
    #[doc(hidden)]
    pub force_null: &'a [usize],
    #[doc(hidden)]
    pub force_not_null: &'a [usize],
}

#[derive(Clone, Copy)]
pub(crate) struct CopyIngestOptions<'a> {
    pub(crate) default_marker: Option<&'a str>,
    pub(crate) on_error_ignore: bool,
    pub(crate) reject_limit: Option<usize>,
}

#[derive(Debug)]
#[doc(hidden)]
pub struct CopySkippedRow {
    pub line: usize,
    pub column: String,
    pub value: String,
    error: CassieError,
    _memory: QueryMemoryReservation,
}

impl CopySkippedRow {
    /// Returns the typed row failure for transport diagnostics.
    #[doc(hidden)]
    #[must_use]
    pub fn error(&self) -> &CassieError {
        &self.error
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct CopyIngestResult {
    pub count: usize,
    skipped: Vec<CopySkippedRow>,
    _skipped_memory: QueryMemoryReservation,
}

impl CopyIngestResult {
    #[doc(hidden)]
    #[must_use]
    pub fn skipped(&self) -> &[CopySkippedRow] {
        &self.skipped
    }
}

#[derive(Clone, Copy)]
struct CopyRowsContext<'a, 'guard, 'options> {
    session: &'a CassieSession,
    statement: &'a CopyStatement,
    columns: &'a [CopyColumn],
    cancellation: Option<&'a QueryCancellationHandle>,
    options: CopyIngestOptions<'options>,
    owner: Option<&'a crate::app::CopyCommandOwner>,
    publication: Option<&'a parking_lot::RecursiveRwLockReadGuard<'guard, ()>>,
    controls: &'a cassie_runtime::controls::QueryExecutionControls,
}

impl Cassie {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn copy_from_csv_stdin(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
        payload: &[u8],
    ) -> Result<usize, CassieError> {
        let transactional = session.is_transaction_active();
        let result = self.copy_from_csv_stdin_inner(session, statement, payload, None);
        if result.is_err() && transactional {
            session.mark_transaction_failed();
        }
        result
    }

    /// Copies CSV rows atomically while honoring an external query-cancellation handle.
    ///
    /// # Errors
    ///
    /// Returns an error when cancellation, validation, storage, or execution fails.
    pub fn copy_from_csv_stdin_with_cancellation(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
        payload: &[u8],
        cancellation: &QueryCancellationHandle,
    ) -> Result<usize, CassieError> {
        let transactional = session.is_transaction_active();
        let result =
            self.copy_from_csv_stdin_inner(session, statement, payload, Some(cancellation));
        if result.is_err() && transactional {
            session.mark_transaction_failed();
        }
        result
    }

    fn copy_from_csv_stdin_inner(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
        payload: &[u8],
        cancellation: Option<&QueryCancellationHandle>,
    ) -> Result<usize, CassieError> {
        self.check_storage_recovery_required()?;
        let started = Instant::now();
        let mut controls = crate::midge::adapter::PublicationControlScope::current_query_controls()
            .unwrap_or_else(|| {
                self.runtime.query_controls_with_cancellation(
                    started,
                    cancellation.cloned().unwrap_or_default(),
                )
            });
        session.apply_statement_timeout(&mut controls, started);
        let _effective_controls =
            crate::midge::adapter::PublicationControlScope::enter(Some(&controls));
        let parsed = crate::sql::ast::ParsedStatement {
            raw_sql: String::new(),
            statement: crate::sql::ast::QueryStatement::Copy(statement.clone()),
        };
        self.prepare_transaction_read_view(session, &parsed, &controls)?;
        let (owner, owned_context) = if session.is_transaction_active() {
            let (owner, context) =
                self.capture_bound_copy_command_owner(session, &statement.table, &controls)?;
            (Some(owner), Some(context))
        } else {
            (None, None)
        };
        let fallback_context = owner
            .is_none()
            .then(|| self.binding_context_for_session(Some(session)));
        let context = owned_context
            .as_ref()
            .map(crate::app::CopyBindingContext::context)
            .or(fallback_context.as_ref())
            .expect("COPY binding context");
        let scoped = owner.as_ref().map_or_else(
            || self.clone(),
            |owner| self.with_copy_command_owner(session, owner),
        );
        let mut bound = statement.clone();
        if let Some(owner) = &owner {
            bound.table =
                crate::sql::binder::resolve_relation_name(&bound.table, &scoped.catalog, context)?;
            if !owner.matches_target(&bound.table) {
                return Err(CassieError::Execution(
                    "COPY target changed during binding".into(),
                ));
            }
        }
        let csv_memory;
        let mut rows;
        let decode_started = Instant::now();
        let decoded = super::parse_copy_csv_payload_controlled(
            payload,
            CopyCsvOptions {
                delimiter: ',',
                quote: '"',
                escape: '"',
                null_marker: COPY_NULL,
                force_null: &[],
                force_not_null: &[],
            },
            true,
            &controls,
        );
        memory::phase("decode", decode_started, &controls, decoded.is_ok());
        (rows, csv_memory) = decoded?;
        if statement.header && !rows.is_empty() {
            rows.remove(0);
        }
        let result = scoped
            .copy_from_rows_inner(
                session,
                &bound,
                rows,
                cancellation,
                CopyIngestOptions {
                    default_marker: None,
                    on_error_ignore: false,
                    reject_limit: None,
                },
                owner.as_ref(),
            )
            .map(|result| result.count)
            .map_err(|error| match error {
                CassieError::CopyWritePressureDeadlineExceeded => CassieError::DeadlineExceeded,
                error => error,
            });
        drop(csv_memory);
        result
    }

    pub(crate) fn ingest_copy_rows_with_default_marker(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
        rows: Vec<Vec<Option<String>>>,
        cancellation: Option<&QueryCancellationHandle>,
        options: CopyIngestOptions<'_>,
        owner: Option<&crate::app::CopyCommandOwner>,
    ) -> Result<CopyIngestResult, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            cancellation,
        );
        let transactional = session.is_transaction_active();
        let result =
            self.copy_from_rows_inner(session, statement, rows, cancellation, options, owner);
        if result.is_err() && transactional {
            session.mark_transaction_failed();
        }
        result
    }

    fn copy_from_rows_inner(
        &self,
        session: &CassieSession,
        statement: &CopyStatement,
        rows: Vec<Vec<Option<String>>>,
        cancellation: Option<&QueryCancellationHandle>,
        options: CopyIngestOptions<'_>,
        owner: Option<&crate::app::CopyCommandOwner>,
    ) -> Result<CopyIngestResult, CassieError> {
        check_copy_cancellation(cancellation)?;
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls()
            .ok_or_else(|| CassieError::Execution("COPY requires request controls".into()))?;
        session.install_temporal_session(&controls)?;
        let publication = owner
            .map(|owner| owner.lock_catalog(&controls))
            .transpose()?;
        let database = session.current_database().unwrap_or(&self.default_database);
        let context = self.binding_context_for_session(Some(session));
        let mut statement = statement.clone();
        if let Some(relation_database) = crate::catalog::relation_database_name(&statement.table) {
            if !relation_database.eq_ignore_ascii_case(database) {
                return Err(CassieError::Unsupported(
                    "cross-database relation references are not supported".to_string(),
                ));
            }
        } else {
            statement.table =
                crate::sql::binder::normalize_relation_name(&statement.table, &context)?;
        }
        validate_copy_request(self, session, &statement)?;

        let schema = self
            .catalog
            .get_schema(&statement.table)
            .ok_or_else(|| CassieError::CollectionNotFound(statement.table.clone()))?;
        let columns = copy_columns(&statement, schema.fields.as_slice())?;

        let collections = self.referential_write_collections(&statement.table);
        let mut phase = memory::CopyStagingPhase::new(&controls);
        let result = self.midge.with_transaction_write_gates(
            &collections,
            true,
            &controls.storage_request(),
            || {
                self.stage_and_apply_copy_rows(
                    rows,
                    &CopyRowsContext {
                        session,
                        statement: &statement,
                        columns: &columns,
                        cancellation,
                        options,
                        owner,
                        publication: publication.as_ref(),
                        controls: &controls,
                    },
                    &mut phase,
                )
            },
        );
        let (result, report) = result?;
        if let Some(report) = report {
            let started = Instant::now();
            self.finish_acknowledged_copy_report(&statement.table, report, Some(&controls));
            memory::phase("maintenance", started, &controls, true);
        }
        Ok(result)
    }

    /// Prepares, validates and applies COPY rows while the caller holds the
    /// referential write gates for the target table.
    fn stage_and_apply_copy_rows(
        &self,
        rows: Vec<Vec<Option<String>>>,
        context: &CopyRowsContext<'_, '_, '_>,
        phase: &mut memory::CopyStagingPhase<'_>,
    ) -> Result<
        (
            CopyIngestResult,
            Option<cassie_storage::adapter::DocumentWriteBatchReport>,
        ),
        CassieError,
    > {
        let CopyRowsContext {
            session,
            statement,
            columns,
            cancellation,
            options,
            owner,
            publication,
            controls,
        } = *context;
        let transactional = session.is_transaction_active();
        let batch = if let Some(owner) = owner {
            let publication = publication
                .ok_or_else(|| CassieError::Execution("COPY lost catalog guard".into()))?;
            session.fork_copy_statement_batch_guarded(owner, controls, publication)?
        } else {
            session.fork_statement_batch()?
        };
        let staging = batch.session();
        let _storage_scope = if transactional {
            Some(self.midge.enter_transactional_ddl_scope(
                session.current_database().unwrap_or(&self.default_database),
                staging.transaction_storage_overlay()?,
                false,
            )?)
        } else {
            None
        };
        let working = self.with_statement_metadata_writer(staging)?;
        let mut references = super::foreign_key_checks::ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(&statement.table);
        let mut seen_ids = BTreeSet::new();
        let mut seen_ids_memory = controls.reserve_query_memory(0)?;
        let mut skipped_memory = controls.reserve_query_memory(0)?;
        let mut affected = 0usize;
        let mut skipped_rows = 0usize;
        let mut skipped = Vec::new();

        validate_copy_default_markers(&statement.table, columns, &rows, options, self)?;
        for (row_index, row) in rows.into_iter().enumerate() {
            check_copy_cancellation(cancellation)?;
            let input = match convert_copy_row(columns, row, row_index + 1, options, controls)? {
                CopyRowOutcome::Accepted(input) => input,
                CopyRowOutcome::Skipped(rejected) => {
                    skipped_rows = skipped_rows.saturating_add(1);
                    if options
                        .reject_limit
                        .is_some_and(|limit| skipped_rows > limit)
                    {
                        return Err(reject_limit_error(options.reject_limit));
                    }
                    cassie_runtime::memory::owned::grow_vec(&mut skipped, 1, &mut skipped_memory)?;
                    skipped.push(rejected);
                    continue;
                }
            };
            let CopyInputRow {
                row_id,
                payload: input_payload,
                explicit_json_nulls,
                memory: _input_memory,
            } = input;
            let row_id = row_id.unwrap_or_else(|| Uuid::new_v4().to_string());
            if seen_ids.contains(&row_id) {
                return Err(CassieError::Parse(format!(
                    "COPY row {} duplicates row id '{}'",
                    row_index + 1,
                    row_id
                )));
            }

            let payload = working.apply_insert_defaults(
                &statement.table,
                serde_json::Value::Object(input_payload),
                &explicit_json_nulls,
                Some(staging),
            )?;
            let (prepared, constraints) = working.prepare_document_write_deferring_foreign_keys(
                Some(staging),
                &statement.table,
                payload,
                false,
                None,
            )?;
            memory::reserve_duplicate_id(&mut seen_ids_memory, &row_id)?;
            seen_ids.insert(row_id.clone());
            references.collect(&statement.table, &constraints, &prepared, schema.as_ref())?;
            staging.stage_document_write(&statement.table, row_id, prepared)?;
            affected = affected.saturating_add(1);
            if affected == 1 {
                controls.copy_row_staged(1)?;
            }
        }

        check_copy_cancellation(cancellation)?;
        working.validate_foreign_key_references(Some(staging), &statement.table, &references)?;

        phase.completed();
        let result = CopyIngestResult {
            count: affected,
            skipped,
            _skipped_memory: skipped_memory,
        };
        let report = self.publish_copy_batch(&batch, context, transactional)?;
        Ok((result, report))
    }

    fn publish_copy_batch(
        &self,
        batch: &StatementMutationBatch,
        context: &CopyRowsContext<'_, '_, '_>,
        transactional: bool,
    ) -> Result<Option<cassie_storage::adapter::DocumentWriteBatchReport>, CassieError> {
        if transactional {
            check_copy_cancellation(context.cancellation)?;
            context.session.publish_statement_batch(batch)?;
            return Ok(None);
        }

        let started = Instant::now();
        let report = apply_autocommit_copy_rows(
            self,
            batch.session(),
            &context.statement.table,
            context.controls,
        );
        memory::phase("publication", started, context.controls, report.is_ok());
        report
    }
}

fn validate_copy_default_markers(
    collection: &str,
    columns: &[CopyColumn],
    rows: &[Vec<Option<String>>],
    options: CopyIngestOptions<'_>,
    cassie: &Cassie,
) -> Result<(), CassieError> {
    let Some(marker) = options.default_marker else {
        return Ok(());
    };
    let constraints = cassie.catalog.get_constraints(collection);
    for row in rows {
        for (column, value) in columns.iter().zip(row) {
            if value.as_deref() != Some(marker) {
                continue;
            }
            let CopyColumn::Field(field) = column else {
                return Err(cassie_runtime::DiagnosticError::new(
                    "22P04",
                    "COPY default marker cannot fill the row id",
                )
                .into());
            };
            let has_default = constraints.iter().any(|constraint| {
                constraint.field == field.name
                    && (constraint.default_value.is_some()
                        || constraint.default_expression.is_some()
                        || constraint.default_sequence.is_some()
                        || constraint.identity.is_some())
            });
            if !has_default {
                return Err(cassie_runtime::DiagnosticError::new(
                    "22P04",
                    format!("column \"{}\" has no default value", field.name),
                )
                .into());
            }
        }
    }
    Ok(())
}

fn apply_autocommit_copy_rows(
    cassie: &Cassie,
    staging: &CassieSession,
    table: &str,
    controls: &QueryExecutionControls,
) -> Result<Option<cassie_storage::adapter::DocumentWriteBatchReport>, CassieError> {
    // Autocommit COPY has no COMMIT, so run its parent-side check here: an
    // explicit `_id` can replace a referenced key that children still use.
    cassie.validate_staged_parent_references(staging)?;
    let writes = staging.exact_current_write_snapshot(table);
    if writes.is_empty() {
        return Ok(None);
    }

    let (operations, _publication_memory) = memory::publication_operations(&writes, controls)?;
    controls.check_interruption()?;
    let mut options = cassie.buffered_document_write_options(table);
    options.refresh_after_commit = false;
    let canonical = cassie.midge.canonical_collection_name(table);
    let writes = std::collections::BTreeMap::from([(table.to_owned(), operations)]);
    let mut reports = cassie.midge.apply_borrowed_copy_write_batches(
        &writes,
        &options,
        &controls.storage_request(),
    )?;
    Ok(Some(reports.remove(&canonical).unwrap_or_default()))
}

fn reject_limit_error(limit: Option<usize>) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "22P02",
        format!(
            "skipped more than REJECT_LIMIT ({}) rows due to data type incompatibility",
            limit.unwrap_or_default()
        ),
    )
    .into()
}

fn check_copy_cancellation(
    cancellation: Option<&QueryCancellationHandle>,
) -> Result<(), CassieError> {
    if cancellation.is_some_and(QueryCancellationHandle::is_canceled) {
        Err(CassieError::QueryCanceled)
    } else {
        Ok(())
    }
}

fn validate_copy_request(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &CopyStatement,
) -> Result<(), CassieError> {
    if session.is_transaction_failed() {
        return Err(CassieError::failed_transaction());
    }
    if statement.format != CopyFormat::Csv {
        return Err(CassieError::Unsupported(
            "COPY only supports FORMAT csv".to_string(),
        ));
    }
    if cassie.catalog.is_materialized_projection(&statement.table)
        || cassie
            .catalog
            .materialized_projection_for_output(&statement.table)
            .is_some()
    {
        return Err(CassieError::Unsupported(format!(
            "materialized projection '{}' is read-only",
            statement.table
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum CopyColumn {
    RowId,
    Field(FieldMeta),
}

#[doc(hidden)]
pub fn copy_columns(
    statement: &CopyStatement,
    fields: &[FieldMeta],
) -> Result<Vec<CopyColumn>, CassieError> {
    if statement.columns.is_empty() {
        return Ok(fields.iter().cloned().map(CopyColumn::Field).collect());
    }

    let has_id_field =
        crate::types::row_identity::declares_id(fields.iter().map(|field| field.name.as_str()));
    let mut out = Vec::with_capacity(statement.columns.len());
    let mut names = BTreeSet::new();

    for column in &statement.columns {
        if crate::types::row_identity::is_identity_reference(column, has_id_field) {
            if !names.insert("_id".to_owned()) {
                return Err(cassie_runtime::DiagnosticError::new(
                    "42701",
                    format!("column \"{column}\" specified more than once"),
                )
                .into());
            }
            out.push(CopyColumn::RowId);
            continue;
        }
        let field = fields
            .iter()
            .find(|field| field.name == *column)
            .or_else(|| {
                fields.iter().find(|field| {
                    crate::sql::ColumnIdentifierPath::matches_stored_field(column, &field.name)
                })
            })
            .ok_or_else(|| {
                CassieError::Planner(format!(
                    "COPY target column '{column}' does not exist in '{}'",
                    statement.table
                ))
            })?;
        let identity = field.name.to_ascii_lowercase();
        if !names.insert(identity) {
            return Err(cassie_runtime::DiagnosticError::new(
                "42701",
                format!("column \"{}\" specified more than once", field.name),
            )
            .into());
        }
        out.push(CopyColumn::Field(field.clone()));
    }

    Ok(out)
}

fn copy_value_to_json(
    value: Option<String>,
    field: &FieldMeta,
    controls: &QueryExecutionControls,
) -> Result<(serde_json::Value, Option<QueryMemoryReservation>), CassieError> {
    let Some(mut value) = value else {
        return Ok((serde_json::Value::Null, None));
    };
    if let Some(session) = controls.temporal_session() {
        use crate::types::session_text::text_in_session;
        if let Some(stored) = text_in_session(&value, &field.data_type, &session)? {
            value = stored;
        }
    }

    if matches!(&field.data_type, DataType::Json | DataType::Jsonb) {
        let parsed = cassie_runtime::accounted::json_arena::parse_value(value.as_bytes(), controls)
            .map_err(|error| match error {
                cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
                    let detail =
                        cassie_runtime::accounted::json_arena::syntax_error(value.as_bytes());
                    cassie_runtime::DiagnosticError::new(
                        "22P02",
                        format!("field '{}' expects JSON: {detail}", field.name),
                    )
                    .into()
                }
                cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error,
            })?;
        if field.data_type == DataType::Jsonb {
            crate::types::jsonb::format(parsed.get()).map_err(CassieError::TypeInput)?;
        }
        let (value, memory) = parsed.into_parts();
        return Ok((value, Some(memory)));
    }

    let allocation = match &field.data_type {
        DataType::Vector(_) | DataType::Array(_) => {
            let bytes = cassie_runtime::accounted::json::decoded_text_bytes(value.as_bytes())?;
            Some(controls.reserve_query_memory(bytes)?)
        }
        _ => None,
    };
    let value = copy_non_json_value(value, field)?;
    let memory = allocation
        .map(|mut reservation| {
            let retained = cassie_runtime::accounted::json::retained_bytes(&value)?;
            if retained > reservation.bytes() {
                reservation.try_grow(retained - reservation.bytes())?;
            } else {
                reservation.shrink_to(retained);
            }
            Ok::<_, CassieError>(reservation)
        })
        .transpose()?;
    Ok((value, memory))
}

fn copy_non_json_value(value: String, field: &FieldMeta) -> Result<serde_json::Value, CassieError> {
    match &field.data_type {
        DataType::SmallInt | DataType::Int | DataType::BigInt => {
            copy_integer_value(&value, &field.data_type)
        }
        DataType::Float => {
            let parsed = crate::types::float_input::parse(&value)?;
            serde_json::Number::from_f64(parsed)
                .map(serde_json::Value::Number)
                .ok_or(CassieError::FloatInput(
                    crate::types::FloatInputError::Range,
                ))
        }
        DataType::ObjectId(_) => crate::types::object_id::parse_oid_text(&value)
            .map(serde_json::Value::from)
            .map_err(CassieError::from),
        DataType::Extended(kind) => kind
            .parse_text(&value)
            .map(|typed| typed.to_json())
            .map_err(CassieError::from),
        DataType::Boolean => parse_copy_bool(&value)
            .map(serde_json::Value::Bool)
            .ok_or_else(|| crate::types::BooleanInputError.into()),
        DataType::Enum(_) => Err(enum_copy_unsupported(&field.name)),
        DataType::Array(element_type) if matches!(**element_type, DataType::Enum(_)) => {
            Err(enum_copy_unsupported(&field.name))
        }
        DataType::Array(element_type) if matches!(**element_type, DataType::Composite(_)) => {
            Err(CassieError::Unsupported(format!(
                "COPY into composite array field '{}' is not supported",
                field.name
            )))
        }
        DataType::Array(element_type) => {
            crate::types::array::parse_text_array(&value, element_type).map_err(|error| {
                let message = format!("field '{}' expects array: {error}", field.name);
                match error {
                    crate::types::array::TextArrayError::Invalid(_) => CassieError::Parse(message),
                    crate::types::array::TextArrayError::TypeInput(error) => {
                        CassieError::TypeInput(error)
                    }
                    crate::types::array::TextArrayError::UnsupportedJsonDocumentNull => {
                        CassieError::Unsupported(message)
                    }
                }
            })
        }
        DataType::Vector(_) => serde_json::from_str(&value).map_err(|error| {
            cassie_runtime::DiagnosticError::new(
                "22P02",
                format!("field '{}' expects JSON: {error}", field.name),
            )
            .into()
        }),
        DataType::Name => Ok(serde_json::Value::String(crate::types::name::parse_text(
            &value,
        ))),
        DataType::Null
        | DataType::JsonPath
        | DataType::Text
        | DataType::Char { .. }
        | DataType::Varchar { .. }
        | DataType::Uuid
        | DataType::Bytea
        | DataType::Date
        | DataType::Time
        | DataType::Timestamp => Ok(serde_json::Value::String(value)),
        DataType::Composite(_) => Err(CassieError::Unsupported(format!(
            "COPY into composite field '{}' is pending under #828",
            field.name
        ))),
        DataType::Domain(_) => Err(CassieError::Unsupported(format!(
            "COPY field '{}' reached the text parser as an unflattened domain",
            field.name
        ))),
        DataType::Json | DataType::Jsonb => unreachable!("JSON fields use the controlled parser"),
    }
}

fn copy_integer_value(value: &str, data_type: &DataType) -> Result<serde_json::Value, CassieError> {
    use crate::types::integer::{IntegerInputError, IntegerWidth};
    let width = IntegerWidth::from_data_type(data_type).expect("integer COPY field");
    crate::types::integer::parse(value, width)
        .map(serde_json::Value::from)
        .map_err(|error| {
            let syntax = width.syntax_message();
            let (state, message) = match error {
                IntegerInputError::Syntax => ("22P02", format!("{syntax}: \"{value}\"")),
                IntegerInputError::Range => (
                    "22003",
                    format!(
                        "value \"{value}\" is out of range for type {}",
                        syntax
                            .strip_prefix("invalid input syntax for type ")
                            .unwrap_or(syntax)
                    ),
                ),
            };
            cassie_runtime::DiagnosticError::new(state, message).into()
        })
}

fn parse_copy_bool(raw: &str) -> Option<bool> {
    crate::types::boolean::parse_text(raw)
}

/// Enum values are not part of the v0.4.0 COPY contract (#827).
fn enum_copy_unsupported(field: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "0A000",
        format!("COPY into enum field '{field}' is not supported"),
    )
    .into()
}

#[cfg(test)]
fn parse_csv_payload_with_null_policy(
    payload: &[u8],
    options: CopyCsvOptions<'_>,
    empty_unquoted_is_null: bool,
) -> Result<Vec<Vec<Option<String>>>, CassieError> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| CassieError::Parse("COPY payload must be UTF-8".to_string()))?;
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = CsvField::default();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            ch if in_quotes && ch == options.escape && chars.peek() == Some(&options.quote) => {
                field.value.push(options.quote);
                chars.next();
            }
            ch if ch == options.quote => {
                in_quotes = !in_quotes;
                field.started = true;
                field.quoted = true;
            }
            ch if ch == options.delimiter && !in_quotes => {
                field.push_into(
                    &mut row,
                    options.null_marker,
                    empty_unquoted_is_null,
                    options.force_null,
                    options.force_not_null,
                );
            }
            '\n' if !in_quotes => {
                push_csv_row(
                    &mut rows,
                    &mut row,
                    &mut field,
                    options.null_marker,
                    empty_unquoted_is_null,
                    options.force_null,
                    options.force_not_null,
                );
            }
            '\r' if !in_quotes => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                push_csv_row(
                    &mut rows,
                    &mut row,
                    &mut field,
                    options.null_marker,
                    empty_unquoted_is_null,
                    options.force_null,
                    options.force_not_null,
                );
            }
            _ => {
                field.value.push(ch);
                field.started = true;
            }
        }
    }

    if in_quotes {
        return Err(
            cassie_runtime::DiagnosticError::new("22P04", "unterminated CSV quoted field").into(),
        );
    }
    if field.started || !row.is_empty() {
        push_csv_row(
            &mut rows,
            &mut row,
            &mut field,
            options.null_marker,
            empty_unquoted_is_null,
            options.force_null,
            options.force_not_null,
        );
    }

    Ok(rows)
}

#[cfg(test)]
fn push_csv_row(
    rows: &mut Vec<Vec<Option<String>>>,
    row: &mut Vec<Option<String>>,
    field: &mut CsvField,
    null_marker: &str,
    empty_unquoted_is_null: bool,
    force_null: &[usize],
    force_not_null: &[usize],
) {
    field.push_into(
        row,
        null_marker,
        empty_unquoted_is_null,
        force_null,
        force_not_null,
    );
    rows.push(std::mem::take(row));
}

#[cfg(test)]
#[derive(Default)]
struct CsvField {
    value: String,
    started: bool,
    quoted: bool,
}

#[cfg(test)]
impl CsvField {
    /// PostgreSQL CSV treats only an unquoted null marker as NULL.
    fn push_into(
        &mut self,
        row: &mut Vec<Option<String>>,
        null_marker: &str,
        empty_unquoted_is_null: bool,
        force_null: &[usize],
        force_not_null: &[usize],
    ) {
        let field = std::mem::take(self);
        let index = row.len();
        let marker_match = field.value == null_marker;
        let empty_match = empty_unquoted_is_null && field.value.is_empty() && !field.quoted;
        let is_null = if field.quoted {
            marker_match && force_null.contains(&index)
        } else {
            (marker_match || empty_match) && !force_not_null.contains(&index)
        };
        row.push((!is_null).then_some(field.value));
    }
}

#[cfg(test)]
fn parse_csv_payload(payload: &[u8]) -> Result<Vec<Vec<Option<String>>>, CassieError> {
    parse_csv_payload_with_null_policy(
        payload,
        CopyCsvOptions {
            delimiter: ',',
            quote: '"',
            escape: '"',
            null_marker: COPY_NULL,
            force_null: &[],
            force_not_null: &[],
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::parse_csv_payload;

    #[test]
    fn should_parse_copy_csv_quoted_newlines() {
        // Arrange
        let payload = b"row-1,\"first line\nsecond line\"\n";

        // Act
        let rows = parse_csv_payload(payload).expect("quoted newline");

        // Assert
        assert_eq!(
            rows,
            vec![vec![
                Some("row-1".to_string()),
                Some("first line\nsecond line".to_string())
            ]]
        );
    }

    #[test]
    fn should_parse_copy_csv_escaped_quotes() {
        // Arrange
        let payload = b"row-1,\"a \"\"quoted\"\" value\"\n";

        // Act
        let rows = parse_csv_payload(payload).expect("escaped quotes");

        // Assert
        assert_eq!(rows[0][1], Some("a \"quoted\" value".to_string()));
    }

    #[test]
    fn should_treat_quoted_copy_null_marker_as_literal() {
        // Arrange
        let payload = b"row-1,\\N,\"\\N\"\n";

        // Act
        let rows = parse_csv_payload(payload).expect("null markers");

        // Assert
        assert_eq!(
            rows[0],
            vec![Some("row-1".to_string()), None, Some("\\N".to_string())]
        );
    }

    #[test]
    fn should_parse_unquoted_empty_csv_fields_as_null_in_every_position() {
        // Arrange
        let payload = b",\"\",\r\n\"q\",,";

        // Act
        let rows = parse_csv_payload(payload).expect("empty fields");

        // Assert
        assert_eq!(
            rows,
            vec![
                vec![None, Some(String::new()), None],
                vec![Some("q".to_string()), None, None],
            ]
        );
    }
}
