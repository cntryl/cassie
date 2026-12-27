//! Bind and check the fixed-owner form written by PostgreSQL restore files.

use super::context::{normalize_relation_path, resolve_relation_or_sequence_path};
use super::schema_create_table::canonical_relation_path;
use crate::catalog::{virtual_views, Catalog};
use crate::sql::ast::{IdentifierPath, OwnerTarget};
use cassie_binder::BindingContext;
use cassie_runtime::{CassieError, CatalogObjectKind, DiagnosticError};

pub(super) fn bind(
    name: &IdentifierPath,
    target: OwnerTarget,
    role: &str,
    if_exists: bool,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<IdentifierPath, CassieError> {
    let resolved = match resolve_relation_or_sequence_path(name, catalog, context) {
        Ok(resolved) => resolved,
        Err(error) if if_exists && missing_relation(&error) => {
            return canonical_relation_path(&normalize_relation_path(name, context)?);
        }
        Err(error) => return Err(error),
    };
    confirm(&resolved, target, role, if_exists, catalog)?;
    canonical_relation_path(&resolved)
}

pub(crate) fn target_is_missing(
    name: &IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
) -> bool {
    resolve_relation_or_sequence_path(name, catalog, context)
        .is_err_and(|error| missing_relation(&error))
}

fn missing_relation(error: &CassieError) -> bool {
    matches!(
        error,
        CassieError::CatalogObjectNotFound {
            kind: CatalogObjectKind::Relation,
            ..
        }
    )
}

pub(crate) fn confirm(
    name: &str,
    target: OwnerTarget,
    role: &str,
    if_exists: bool,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let ordinary = catalog.relation_exists(name);
    let sequence = !ordinary && catalog.sequence_exists(name);
    let system = virtual_views::schema_exists(name);
    if !ordinary && !sequence && !system {
        return if if_exists {
            Ok(())
        } else {
            Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: name.to_owned(),
            })
        };
    }
    let (matches_kind, required) = match target {
        OwnerTarget::Relation => (
            sequence || ordinary && !catalog.is_materialized_projection(name) && !system,
            "a table, view or sequence",
        ),
        OwnerTarget::View => (catalog.get_view(name).is_some(), "a view"),
        OwnerTarget::Sequence => (sequence, "a sequence"),
    };
    if !matches_kind {
        let relation = crate::catalog::local_name(name);
        return Err(
            DiagnosticError::new("42809", format!("\"{relation}\" is not {required}")).into(),
        );
    }
    if role == "root" {
        return Ok(());
    }
    if catalog.get_role(role).is_none() {
        return Err(CassieError::CatalogObjectNotFound {
            kind: CatalogObjectKind::Role,
            name: role.to_owned(),
        });
    }
    Err(CassieError::Unsupported(
        "changing relation ownership is not supported".into(),
    ))
}
