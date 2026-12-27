//! Identity column rules for `INSERT`: `GENERATED ALWAYS` rejects explicit
//! values unless `OVERRIDING SYSTEM VALUE`, and `OVERRIDING USER VALUE`
//! discards explicit identity values so the sequence supplies them.
use super::{Cassie, FieldMeta, QueryError};
use crate::sql::ast::InsertStatement;
use cassie_mutations::ColumnGeneration;

pub(super) fn apply_identity_policy<T>(
    cassie: &Cassie,
    statement: &InsertStatement,
    fields: Vec<FieldMeta>,
    rows: Vec<Vec<T>>,
    is_default: impl Fn(&T) -> bool,
) -> Result<(Vec<FieldMeta>, Vec<Vec<T>>), QueryError> {
    let constraints = cassie.catalog.get_constraints(statement.table.as_ref());
    let identity = |field: &FieldMeta| {
        constraints
            .iter()
            .find(|constraint| constraint.field == field.name)
            .and_then(|constraint| {
                if constraint.generated.is_some() {
                    return Some(ColumnGeneration::Expression);
                }
                constraint.identity.map(ColumnGeneration::Identity)
            })
    };
    cassie_mutations::apply_identity_policy(
        statement.overriding,
        fields,
        rows,
        identity,
        |field| &field.name,
        is_default,
    )
    .map_err(|error| QueryError::Cassie(error.into()))
}
