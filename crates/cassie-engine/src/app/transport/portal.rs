//! Retained document-cursor operations for streaming portal transports.

use crate::app::StatementReadScope;
use crate::app::{Cassie, CassieSession, PortalReadSpec};
use crate::executor::batch::BatchRow;
use crate::runtime::PgwireQueryAdmission;
use crate::sql::ast::{ParsedStatement, QueryStatement, SelectItem};
use crate::types::row_identity::{is_identity_reference, ROW_IDENTITY_COLUMN};
use crate::types::Value;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::adapter::{MidgeRowCursor, RowDecode};

pub(crate) mod copy_out;

#[doc(hidden)]
pub mod sorted;

#[cfg(any(test, feature = "transport-test-hooks"))]
#[doc(hidden)]
pub mod test_hooks;

#[cfg(feature = "scratch-held-write-test-hooks")]
#[doc(hidden)]
pub mod held_scratch_test;

/// Opaque cursor ownership retained by a suspended wire portal.
///
/// The cursor pins its Midge read transaction and its admitted snapshot memory.
/// Keeping the handle across Execute messages prevents later session writes
/// from replacing the snapshot used by the first page.
#[derive(Debug)]
pub struct RetainedPortal {
    cursor: MidgeRowCursor,
}

/// One current read plan paired with the cursor that will serve this page.
pub struct PortalReadPage {
    spec: PortalReadSpec,
    cursor: MidgeRowCursor,
}

/// Runs one cursor page as a statement: on the worker it waited for, under
/// controls that carry the session's `statement_timeout`.
///
/// # Errors
/// Returns admission, cancellation, deadline or page errors.
pub fn run_portal_page<T>(
    cassie: &Cassie,
    session: &CassieSession,
    admission: (&QueryCancellationHandle, Option<PgwireQueryAdmission>),
    page: impl FnOnce(&QueryExecutionControls) -> Result<T, CassieError>,
) -> Result<T, CassieError> {
    let (_running, controls) = cassie.claim_pgwire_statement(session, admission)?;
    page(&controls)
}

/// The freshly resolved semantic plan for one portal Execute.
pub struct PortalReadPlan {
    spec: Option<PortalReadSpec>,
}

impl PortalReadPlan {
    /// Reports whether the current plan can be considered for direct cursor use.
    #[must_use]
    pub const fn has_direct_cursor_plan(&self) -> bool {
        self.spec.is_some()
    }
}

/// Result of the engine's cursor-plan decision for a transport Execute.
pub enum PortalCursorDecision {
    /// A direct cursor is available for this page.
    Cursor(PortalReadPage),
    /// Use the transport's materialized fallback, retaining the old handle only
    /// when plan resolution returned no direct cursor plan.
    Fallback(Option<RetainedPortal>),
}

/// Resolves the current read plan before the transport takes a suspended cursor.
///
/// # Errors
/// Returns query planning errors.
pub fn resolve_portal_read_plan(
    cassie: &Cassie,
    session: &CassieSession,
    parsed: ParsedStatement,
) -> Result<PortalReadPlan, CassieError> {
    let spec = cassie.resolve_portal_read_spec(session, parsed)?;
    Ok(PortalReadPlan { spec })
}

/// Opens a cursor from a resolved plan or reuses the exact suspended cursor.
///
/// A retained cursor bypasses staged-write and virtual-view fallbacks while
/// continuing its pinned snapshot. Fresh plan resolution still occurs before
/// the caller removes the cursor from transport state.
///
/// # Errors
/// Returns snapshot, storage, or resource errors.
pub fn open_portal_page(
    cassie: &Cassie,
    session: &CassieSession,
    plan: PortalReadPlan,
    retained: Option<RetainedPortal>,
) -> Result<PortalCursorDecision, CassieError> {
    let Some(mut spec) = plan.spec else {
        return Ok(PortalCursorDecision::Fallback(retained));
    };
    let owner = session.repeatable_committed_read(
        &cassie.midge,
        session
            .current_database()
            .unwrap_or(&cassie.default_database),
    )?;
    // Preserve the repeatable-read check and temporary scope before deciding
    // whether this page reuses a cursor or takes a materialized fallback.
    let _read_scope = StatementReadScope::enter(owner.as_ref());
    // Views, system catalogs and materialized relations have no rows under
    // their own name, so only the ordinary read path can answer for them.
    if retained.is_none()
        && (crate::catalog::virtual_views::schema(&spec.collection).is_some()
            || cassie.catalog.get_view(&spec.collection).is_some()
            || cassie.catalog.is_materialized_projection(&spec.collection)
            || session.has_collection_changes(&spec.collection)
            || cassie
                .catalog
                .collection_storage_id(&spec.collection)
                .is_some_and(|table| session.has_truncated(table)))
    {
        return Ok(PortalCursorDecision::Fallback(None));
    }
    if spec.includes_wildcard {
        let Some(schema) = cassie.catalog.get_schema(&spec.collection) else {
            return Ok(PortalCursorDecision::Fallback(None));
        };
        for field in &schema.fields {
            if !spec.source_fields.iter().any(|source| {
                crate::sql::ColumnIdentifierPath::matches_stored_field(source, &field.name)
            }) {
                spec.source_fields
                    .push(crate::sql::ColumnIdentifierPath::stored_field_key(
                        &field.name,
                    ));
            }
        }
    }

    // The retained cursor itself continues its original read snapshot.
    let cursor = if let Some(retained) = retained {
        retained.cursor
    } else {
        let Some(cursor) = cassie.midge.open_row_cursor_with_traversal(
            &spec.collection,
            RowDecode::ProjectedHistorical(spec.source_fields.clone()),
            spec.traversal,
        )?
        else {
            return Ok(PortalCursorDecision::Fallback(None));
        };
        cursor
    };
    Ok(PortalCursorDecision::Cursor(PortalReadPage {
        spec,
        cursor,
    }))
}

/// Fetches and projects one admitted page while preserving the cursor owner.
///
/// `requested_rows` must already be capped by the transport's result window.
/// The returned handle is the only way to continue this exact snapshot.
///
/// # Errors
/// Returns storage, projection, cancellation, deadline, or memory-admission errors.
pub fn fetch_portal_page(
    cassie: &Cassie,
    mut page: PortalReadPage,
    parsed: &ParsedStatement,
    columns: &[ColumnMeta],
    requested_rows: usize,
    controls: &QueryExecutionControls,
) -> Result<(RetainedPortal, QueryResult, bool, usize), CassieError> {
    #[cfg(any(test, feature = "transport-test-hooks"))]
    test_hooks::before_cursor_page(cassie, controls);
    let documents = page.cursor.next_accounted_page(
        &cassie.midge,
        requested_rows,
        &controls.storage_request(),
    )?;
    let has_more = documents.has_more();
    if !matches!(&parsed.statement, QueryStatement::Select(_)) {
        return Err(CassieError::Execution(
            "streaming portal requires a select statement".to_owned(),
        ));
    }
    let result = portal_document_result(cassie, &page.spec, columns, documents, controls)?;
    let peak_bytes = controls.peak_query_memory_bytes();
    Ok((
        RetainedPortal {
            cursor: page.cursor,
        },
        result,
        has_more,
        peak_bytes,
    ))
}

fn portal_document_result(
    cassie: &Cassie,
    spec: &PortalReadSpec,
    columns: &[ColumnMeta],
    mut documents: cassie_storage::adapter::AccountedDocumentPage,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, CassieError> {
    let schema = cassie.catalog.get_schema(&spec.collection);
    let mut builder = QueryResult::try_builder(controls)?;
    for column in columns {
        builder.try_push_column(column)?;
    }
    builder.try_set_command("SELECT")?;
    builder.set_returns_rows();
    // Identifier parsing and lookup builders allocate bounded scratch during
    // both the sizing pass and conversion, so admit it before either runs.
    let _identifiers =
        controls.reserve_query_memory(portal_identifier_bytes(spec, schema.as_ref())?)?;
    let rows = crate::executor::scan::RowTemplate::projected(&spec.source_fields, schema.as_ref());
    let _rows_memory = controls.reserve_query_memory(rows.shared_bytes()?)?;
    while let Some(document) = documents.pop_document() {
        controls.check_interruption()?;
        let (_projection, row) =
            crate::executor::scan::own_document(document.document(), &rows, controls)
                .map_err(CassieError::from)?;
        builder.try_push_values(portal_projection_values(
            &spec.projection,
            &row,
            schema.as_ref(),
        ))?;
    }
    builder.finish()
}

fn portal_identifier_bytes(
    spec: &PortalReadSpec,
    schema: Option<&cassie_catalog::CollectionSchema>,
) -> Result<usize, CassieError> {
    use cassie_runtime::memory::retained::{add, mul};

    let catalog_longest = schema
        .into_iter()
        .flat_map(|schema| &schema.fields)
        .map(|field| field.name.len())
        .max()
        .unwrap_or(0);
    let source_longest = spec
        .source_fields
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0);
    let projection_longest = spec
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::Column { name, .. }
            | SelectItem::Expr {
                expr: crate::sql::ast::Expr::Column(name),
                ..
            } => Some(name.len()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let longest = catalog_longest
        .max(source_longest)
        .max(projection_longest)
        .max(ROW_IDENTITY_COLUMN.len());
    add(512, add(mul(longest, 32)?, mul(catalog_longest, 8)?)?)
}

fn portal_projection_values<'a>(
    projection: &'a [SelectItem],
    row: &'a BatchRow,
    schema: Option<&'a cassie_catalog::CollectionSchema>,
) -> impl Iterator<Item = &'a Value> + Clone {
    let schema_has_id = schema.is_some_and(cassie_catalog::CollectionSchema::declares_id);
    projection.iter().flat_map(move |item| {
        let wildcard = matches!(item, SelectItem::Wildcard)
            || matches!(item, SelectItem::Column { name, .. }
                if crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name));
        let column = match item {
            SelectItem::Column { name, .. }
            | SelectItem::Expr {
                expr: crate::sql::ast::Expr::Column(name),
                ..
            } if !crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name) => {
                Some(if is_identity_reference(name, schema_has_id) {
                    ROW_IDENTITY_COLUMN
                } else {
                    name.as_str()
                })
            }
            _ => None,
        };
        schema
            .into_iter()
            .flat_map(|schema| &schema.fields)
            .filter(move |_| wildcard)
            .map(move |field| {
                let key = crate::sql::ColumnIdentifierPath::stored_field_key(&field.name);
                row.get(&key).unwrap_or(&Value::Null)
            })
            .chain(column.map(|name| row.get(name).unwrap_or(&Value::Null)))
    })
}

#[cfg(test)]
mod relation_shape_tests {
    use super::portal_projection_values;
    use crate::executor::batch::BatchRow;
    use crate::sql::ast::QueryStatement;
    use crate::types::{DataType, Value};
    use cassie_catalog::{CollectionSchema, FieldMeta};

    #[test]
    fn should_map_base_explicit_internal_identity_without_exposing_it_in_star() {
        // Arrange
        let row = BatchRow::new(vec![
            ("_id".into(), Value::String("row-1".to_owned())),
            ("name".into(), Value::String("Ada".to_owned())),
        ]);
        let parsed = crate::sql::parse_statement("SELECT id FROM items").expect("select statement");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let values = portal_projection_values(&select.projection, &row, None).collect::<Vec<_>>();

        // Assert
        assert_eq!(values, [&Value::String("row-1".to_owned())]);
    }

    #[test]
    fn should_project_a_direct_qualified_star_from_the_visible_schema() {
        // Arrange
        let schema = CollectionSchema {
            collection: "items".to_owned(),
            fields: vec![FieldMeta {
                name: "name".to_owned(),
                data_type: DataType::Text,
                domain: None,
                is_indexed: false,
                boost: None,
            }],
        };
        let row = BatchRow::new(vec![
            ("_id".into(), Value::String("row-1".to_owned())),
            ("name".into(), Value::String("Ada".to_owned())),
        ]);
        let parsed =
            crate::sql::parse_statement("SELECT items.* FROM items").expect("qualified star");
        let QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let values =
            portal_projection_values(&select.projection, &row, Some(&schema)).collect::<Vec<_>>();

        // Assert
        assert_eq!(values, [&Value::String("Ada".to_owned())]);
    }
}
