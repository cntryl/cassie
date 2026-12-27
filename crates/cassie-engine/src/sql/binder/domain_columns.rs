//! The domains that columns are declared with. Expressions read a column with
//! the type under its domain, so only `pg_typeof` looks here.
use super::{Catalog, QuerySource};
use crate::sql::ColumnIdentifierPath;
use crate::types::DomainRef;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(super) struct DomainColumns(HashMap<String, DomainRef>);

impl DomainColumns {
    /// The columns of the tables that `source` reads directly.
    pub(super) fn of(source: &QuerySource, catalog: &Catalog) -> Self {
        let mut columns = Self::default();
        if catalog.has_domain_types() {
            columns.add(source, None, catalog);
        }
        columns
    }

    fn add(&mut self, source: &QuerySource, alias: Option<&str>, catalog: &Catalog) {
        match source {
            QuerySource::Collection(name) => {
                let Some(schema) = catalog.get_schema(name) else {
                    return;
                };
                let qualifiers = alias.map_or_else(
                    || crate::catalog::qualifier_variants(name),
                    |alias| {
                        let written = ColumnIdentifierPath::parse(alias)
                            .map_or_else(|_| alias.to_owned(), |path| path.namespace_key());
                        vec![cassie_binder::aliases::qualifier(alias), written]
                    },
                );
                for field in schema.fields {
                    let Some(domain) = field.domain else {
                        continue;
                    };
                    let key = ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
                    for qualifier in &qualifiers {
                        self.0.insert(format!("{qualifier}.{key}"), domain.clone());
                    }
                    self.0.insert(key, domain);
                }
            }
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } if column_aliases.is_empty() => self.add(source, Some(alias), catalog),
            QuerySource::TableSample { source, .. } => self.add(source, alias, catalog),
            QuerySource::Join { left, right, .. } => {
                self.add(left, None, catalog);
                self.add(right, None, catalog);
            }
            _ => {}
        }
    }

    /// Adds the domains of another image of a row, such as the proposed row of
    /// an upsert.
    pub(super) fn add_image(&mut self, qualifier: &str, fields: &[cassie_catalog::FieldMeta]) {
        for field in fields {
            if let Some(domain) = &field.domain {
                let key = ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
                self.0.insert(format!("{qualifier}.{key}"), domain.clone());
            }
        }
    }

    /// Adds the columns of an enclosing query that no column of this one hides.
    pub(super) fn add_outer(&mut self, outer: &Self, is_hidden: impl Fn(&str) -> bool) {
        for (name, domain) in &outer.0 {
            if !is_hidden(name) {
                self.0.entry(name.clone()).or_insert_with(|| domain.clone());
            }
        }
    }

    pub(super) fn get(&self, name: &str) -> Option<&DomainRef> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(name).or_else(|| {
            let path = ColumnIdentifierPath::parse(name).ok()?;
            self.0.get(&path.namespace_key())
        })
    }
}
