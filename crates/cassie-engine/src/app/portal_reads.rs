use super::{Cassie, CassieSession};
use crate::sql::ast::{QuerySource, SelectItem};
use cassie_runtime::CassieError;

#[derive(Debug, Clone)]
pub(crate) struct PortalReadSpec {
    pub(crate) collection: String,
    pub(crate) projection: Vec<SelectItem>,
    pub(crate) source_fields: Vec<String>,
    pub(crate) includes_wildcard: bool,
    pub(crate) traversal: cassie_storage::adapter::RowTraversal<'static>,
}

impl Cassie {
    pub(crate) fn resolve_portal_read_spec(
        &self,
        session: &CassieSession,
        parsed: crate::sql::ast::ParsedStatement,
    ) -> Result<Option<PortalReadSpec>, CassieError> {
        let controls = self.runtime.query_controls(std::time::Instant::now());
        let physical = self.compile_physical_plan(parsed, Some(session), Some(&controls))?;
        Ok(self.portal_read_spec(&physical))
    }

    pub(super) fn portal_read_spec(
        &self,
        physical: &crate::planner::physical::PhysicalPlan,
    ) -> Option<PortalReadSpec> {
        if physical.logical.filter.is_some()
            || !physical.logical.order.is_empty()
            || !physical.logical.group_by.is_empty()
            || physical.logical.having.is_some()
            || physical.logical.distinct
            || !physical.logical.distinct_on.is_empty()
            || physical.logical.offset.is_some()
            || physical.logical.set.is_some()
        {
            return None;
        }
        let QuerySource::Collection(collection) = &physical.logical.source else {
            return None;
        };
        let mut source_fields = Vec::new();
        let mut includes_wildcard = false;
        for item in &physical.logical.projection {
            match item {
                SelectItem::Wildcard => includes_wildcard = true,
                SelectItem::Column { name, .. }
                | SelectItem::Expr {
                    expr: crate::sql::ast::Expr::Column(name),
                    ..
                } => {
                    let schema = self.catalog.get_schema(collection);
                    let schema_has_id = schema
                        .as_ref()
                        .is_some_and(cassie_catalog::CollectionSchema::declares_id);
                    let physical =
                        if crate::types::row_identity::is_identity_reference(name, schema_has_id) {
                            Some(crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned())
                        } else {
                            schema.and_then(|schema| {
                                schema.fields.iter().find_map(|field| {
                                    crate::sql::ColumnIdentifierPath::matches_stored_field(
                                        name,
                                        &field.name,
                                    )
                                    .then(|| {
                                        crate::sql::ColumnIdentifierPath::stored_field_key(
                                            &field.name,
                                        )
                                    })
                                })
                            })
                        };
                    source_fields.push(physical.unwrap_or_else(|| {
                        crate::sql::ColumnIdentifierPath::stored_row_field_key(name)
                    }));
                }
                _ => return None,
            }
        }
        Some(PortalReadSpec {
            collection: collection.to_string(),
            projection: physical.logical.projection.clone(),
            source_fields,
            includes_wildcard,
            traversal: if physical.logical.limit_value().is_some()
                && physical.logical.order.is_empty()
                && physical.logical.group_by.is_empty()
                && physical.logical.having.is_none()
                && !physical.logical.distinct
                && physical.logical.distinct_on.is_empty()
                && physical.logical.set.is_none()
            {
                cassie_storage::adapter::RowTraversal::VisitedRows
            } else {
                cassie_storage::adapter::RowTraversal::CompleteSource
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_resolve_portal_collection_with_session_search_path() {
        // Arrange
        let path =
            std::env::temp_dir().join(format!("cassie-portal-read-spec-{}", uuid::Uuid::new_v4()));
        let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(&session, "CREATE SCHEMA portal_scope", vec![])
            .expect("create schema");
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE portal_scope.items (payload TEXT)",
                vec![],
            )
            .expect("create table");
        cassie
            .execute_sql(&session, "SET search_path TO portal_scope", vec![])
            .expect("set search path");
        let parsed = crate::sql::parser::parse_statement("SELECT payload FROM items")
            .expect("parse statement");

        // Act
        let spec = cassie
            .resolve_portal_read_spec(&session, parsed)
            .expect("resolve portal read")
            .expect("streamable spec");

        // Assert
        assert!(spec.collection.ends_with(".portal_scope.items"));
        assert_eq!(spec.source_fields, ["payload"]);

        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn should_choose_portal_validation_scope_from_the_sql_source_limit() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("memory Cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE portal_columns (label TEXT) USING columnar",
                vec![],
            )
            .expect("column table");

        // Act
        let full = cassie
            .resolve_portal_read_spec(
                &session,
                crate::sql::parse_statement("SELECT label FROM portal_columns")
                    .expect("full query"),
            )
            .expect("full spec")
            .expect("cursor");
        let bounded = cassie
            .resolve_portal_read_spec(
                &session,
                crate::sql::parse_statement("SELECT label FROM portal_columns LIMIT 1")
                    .expect("bounded query"),
            )
            .expect("bounded spec")
            .expect("cursor");

        let ordered = cassie
            .resolve_portal_read_spec(
                &session,
                crate::sql::parse_statement(
                    "SELECT label FROM portal_columns ORDER BY label LIMIT 1",
                )
                .expect("ordered query"),
            )
            .expect("ordered spec");

        // Assert
        assert!(ordered.is_none());
        assert_eq!(
            full.traversal,
            cassie_storage::adapter::RowTraversal::CompleteSource
        );
        assert_eq!(
            bounded.traversal,
            cassie_storage::adapter::RowTraversal::VisitedRows
        );
    }

    #[test]
    fn should_retain_bound_positional_alias_projection_for_portals() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("memory Cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE portal_alias (first_col TEXT, second_col INT)",
                vec![],
            )
            .expect("create table");
        let parsed =
            crate::sql::parse_statement("SELECT item.renamed FROM portal_alias item(k, renamed)")
                .expect("parse alias query");

        // Act
        let spec = cassie
            .resolve_portal_read_spec(&session, parsed)
            .expect("resolve portal read")
            .expect("streamable spec");

        // Assert
        assert_eq!(spec.source_fields, ["second_col"]);
        assert!(matches!(
            spec.projection.as_slice(),
            [SelectItem::Column { name, .. }] if name == "second_col"
        ));
    }
}
