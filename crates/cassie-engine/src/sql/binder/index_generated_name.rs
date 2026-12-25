//! PostgreSQL-style generated index names within the relation namespace.
use crate::catalog::{derive_scoped_name, generated_object_name, local_name, Catalog};
use cassie_runtime::CassieError;

pub(super) fn generate(
    table: &str,
    fields: &[String],
    catalog: &Catalog,
    database: &str,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<String, CassieError> {
    let table_local = local_name(table);
    let columns = if fields.is_empty() {
        "expression".to_owned()
    } else {
        fields.join("_")
    };
    let mut collision = 0_usize;
    loop {
        let label = if collision == 0 {
            "idx".to_owned()
        } else {
            format!("idx{collision}")
        };
        let local = generated_object_name(&table_local, &columns, &label);
        let scoped = derive_scoped_name(table, |_| local);
        if !catalog.index_relation_name_occupied(&scoped, database, true, controls)? {
            return Ok(scoped);
        }
        collision = collision
            .checked_add(1)
            .ok_or_else(|| CassieError::Planner("no available generated index name".to_owned()))?;
    }
}
