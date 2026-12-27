//! Negative lookup proof for the qualified probe before ordinary SQL names.

use super::Catalog;
use crate::catalog::{split_identifier_path, ProjectionKind, PG_CATALOG_SCHEMA};
use crate::revisions::PgCatalogNames;

impl Catalog {
    pub(super) fn pg_catalog_relation_may_exist(&self, requested: &str) -> bool {
        let Some(alias) = pg_catalog_alias(requested, true) else {
            return true;
        };
        self.state
            .revisions()
            .pg_catalog_names(|| self.collect_pg_catalog_names())
            .contains(&alias)
    }

    fn collect_pg_catalog_names(&self) -> PgCatalogNames {
        let mut names = PgCatalogNames::new();
        let mut record = |stored: &str, eligible: bool| {
            #[cfg(test)]
            super::derived_memo_tests::record_relation_name_visit();
            if !eligible {
                return;
            }
            if let Some(alias) = pg_catalog_alias(stored, false) {
                names.insert(alias);
            }
        };

        // Do not retain one catalog read guard while acquiring another.
        for name in self.state.collections().read().keys() {
            record(name, true);
        }
        for name in self.state.objects().views.read().keys() {
            record(name, true);
        }
        for (name, projection) in self.state.projections().read().iter() {
            record(name, projection.kind == ProjectionKind::Materialized);
        }
        names
    }
}

/// Uses the same folded or quoted path components as `name_matches`. Stored
/// aliases may include a database prefix. The probe itself has just two parts.
fn pg_catalog_alias(raw: &str, exact_qualification: bool) -> Option<[String; 2]> {
    if raw.contains('"') {
        let parts = split_identifier_path(raw).ok()?;
        let [prefix @ .., schema, name] = parts.as_slice() else {
            return None;
        };
        return ((!exact_qualification || prefix.is_empty())
            && schema.eq_ignore_ascii_case(PG_CATALOG_SCHEMA))
        .then(|| [schema.clone(), name.clone()]);
    }

    let mut parts = raw.rsplit('.').map(str::trim);
    let name = parts.next()?;
    let schema = parts.next()?;
    if name.is_empty() || !schema.eq_ignore_ascii_case(PG_CATALOG_SCHEMA) {
        return None;
    }
    if (exact_qualification && parts.next().is_some()) || parts.any(str::is_empty) {
        return None;
    }
    Some([PG_CATALOG_SCHEMA.to_owned(), name.to_ascii_lowercase()])
}
