//! The tables that hold the output of rollups and materialized projections.

use super::QueryError;
use crate::app::Cassie;
use crate::types::Schema;

/// Creates the output table, and gives the catalog its stored identities:
/// comments, grants and locks go by them.
pub(super) fn create(cassie: &Cassie, output: &str, schema: &Schema) -> Result<(), QueryError> {
    cassie
        .midge
        .create_collection(output, schema.clone())
        .map_err(|error| QueryError::General(error.to_string()))?;
    let mut stored = cassie
        .midge
        .collection_metadata(output)?
        .ok_or_else(|| QueryError::General(format!("missing output table '{output}'")))?;
    output.clone_into(&mut stored.name);
    let columns = schema.fields.iter();
    cassie.catalog.register_collection_meta_with_constraints(
        stored,
        columns
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect(),
        Vec::new(),
    );
    Ok(())
}
