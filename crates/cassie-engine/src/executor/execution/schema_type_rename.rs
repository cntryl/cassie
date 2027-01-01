//! Procedures and types of a renamed schema (#2785).
//!
//! Table columns and views hold copies of a type with its name. The catalog
//! reload that ends the rename replaces them, as it does after a restart.

use super::schema_command::schema_namespace_command::{
    object_in_schema, rewrite_relation_name_for_schema,
};
use super::{Cassie, QueryError};
use crate::catalog::{Catalog, CompositeTypeMeta, DomainTypeMeta, EnumTypeMeta, ProcedureMeta};

/// Each record under its new name, with its old one.
pub(super) struct SchemaTypeRenames {
    procedures: Vec<(String, ProcedureMeta)>,
    composites: Vec<(String, CompositeTypeMeta)>,
    enums: Vec<(String, EnumTypeMeta)>,
    domains: Vec<(String, DomainTypeMeta)>,
}

impl SchemaTypeRenames {
    pub(super) fn prepare(cassie: &Cassie, current_schema: &str, next_schema: &str) -> Self {
        let catalog = &cassie.catalog;
        let renamed = |name: &str| {
            object_in_schema(name, current_schema)
                .then(|| rewrite_relation_name_for_schema(name, current_schema, next_schema))
        };
        Self {
            procedures: catalog
                .list_procedures()
                .into_iter()
                .filter_map(|mut procedure| {
                    let next = renamed(&procedure.name)?;
                    Some((std::mem::replace(&mut procedure.name, next), procedure))
                })
                .collect(),
            composites: catalog
                .list_composite_types()
                .into_iter()
                .filter_map(|composite| {
                    let next = renamed(&composite.name)?;
                    Some((composite.name.clone(), composite.with_name(next)))
                })
                .collect(),
            enums: catalog
                .list_enum_types()
                .into_iter()
                .filter_map(|metadata| {
                    let next = renamed(&metadata.name)?;
                    Some((metadata.name.clone(), metadata.with_name(next)))
                })
                .collect(),
            domains: catalog
                .list_domain_types()
                .into_iter()
                .filter_map(|mut domain| {
                    let next = renamed(&domain.name)?;
                    domain.revision = domain.revision.saturating_add(1);
                    Some((std::mem::replace(&mut domain.name, next), domain))
                })
                .collect(),
        }
    }

    /// Applies the new names to `catalog`, in which the rename is checked.
    pub(super) fn register(&self, catalog: &Catalog) {
        for (current, procedure) in &self.procedures {
            catalog.unregister_procedure(current);
            catalog.register_procedure(procedure.clone());
        }
        for (current, composite) in &self.composites {
            catalog.unregister_composite_type(current);
            catalog.register_composite_type(composite.clone());
        }
        for (current, metadata) in &self.enums {
            catalog.unregister_enum_type(current);
            catalog.register_enum_type(metadata.clone());
        }
        for (current, domain) in &self.domains {
            catalog.unregister_domain_type(current);
            catalog.register_domain_type(domain.clone());
        }
    }

    pub(super) fn store(&self, cassie: &Cassie) -> Result<(), QueryError> {
        let midge = &cassie.midge;
        for (current, procedure) in &self.procedures {
            midge.delete_procedure(current)?;
            midge.put_procedure(procedure)?;
        }
        for (current, composite) in &self.composites {
            midge.delete_composite_type(&composite.database, current)?;
            midge.put_composite_type(composite)?;
        }
        for (current, metadata) in &self.enums {
            midge.delete_enum_type(&metadata.database, current)?;
            midge.put_enum_type(metadata)?;
        }
        for (current, domain) in &self.domains {
            midge.delete_domain_type(&domain.database, current)?;
            midge.put_domain_type(domain)?;
        }
        Ok(())
    }
}
