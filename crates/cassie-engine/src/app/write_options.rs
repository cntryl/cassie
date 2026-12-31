use cassie_storage::adapter::DocumentWriteBatchOptions;
use std::collections::BTreeSet;

use super::Cassie;
use crate::catalog::RollupMeta;

impl Cassie {
    pub(crate) fn document_write_options(&self, collection: &str) -> DocumentWriteBatchOptions {
        let mut options = DocumentWriteBatchOptions::buffered(self.midge.write_options_buffered());
        self.add_derived_maintenance_debt_options(collection, &mut options);
        options
    }

    pub(crate) fn buffered_document_write_options(
        &self,
        collection: &str,
    ) -> DocumentWriteBatchOptions {
        let mut options = DocumentWriteBatchOptions::buffered(self.midge.write_options_buffered());
        self.add_derived_maintenance_debt_options(collection, &mut options);
        options
    }

    pub(crate) fn document_write_options_for_collections(
        &self,
        collections: &[String],
    ) -> DocumentWriteBatchOptions {
        let mut options = DocumentWriteBatchOptions::buffered(self.midge.write_options_buffered());
        for collection in collections {
            self.add_derived_maintenance_debt_options(collection, &mut options);
        }
        options
    }

    fn add_derived_maintenance_debt_options(
        &self,
        collection: &str,
        options: &mut DocumentWriteBatchOptions,
    ) {
        let collection = self
            .catalog
            .get_schema(collection)
            .map_or_else(|| collection.to_string(), |schema| schema.collection);
        let rollups = self.rollups_for_source(&collection);
        if !rollups.is_empty() {
            options.record_rollup_maintenance_debt = true;
            options.rollup_change_fields = self.rollup_source_fields(&collection, &rollups);
        }
        if !self
            .catalog
            .materialized_projection_names_using(|materialized| {
                materialized
                    .source_collections
                    .iter()
                    .any(|source| source.eq_ignore_ascii_case(&collection))
            })
            .is_empty()
        {
            options.record_materialized_projection_maintenance_debt = true;
        }
    }

    /// The source fields that `rollups` group by and aggregate, spelled as the
    /// rows of `source` store them.
    pub(super) fn rollup_source_fields(&self, source: &str, rollups: &[RollupMeta]) -> Vec<String> {
        let schema = self.catalog.get_schema(source);
        let mut fields = BTreeSet::new();
        for rollup in rollups {
            fields.insert(rollup.timestamp_field.clone());
            fields.extend(rollup.group_keys.iter().cloned());
            let aggregates = rollup
                .aggregates
                .iter()
                .map(|aggregate| aggregate.expression.as_str());
            for column in cassie_maintenance::rollups::incremental::aggregate_columns(aggregates) {
                let stored = schema.as_ref().and_then(|schema| {
                    schema.fields.iter().find(|field| {
                        crate::sql::ColumnIdentifierPath::reference_matches_stored(
                            &column,
                            &field.name,
                        )
                    })
                });
                fields.extend(stored.map(|field| field.name.clone()));
            }
        }
        fields.into_iter().collect()
    }
}
