//! What the default of an added column gives the rows that the table has
//! (#2332).

use super::{Cassie, NewColumn, QueryError};
use crate::app::CassieSession;
use crate::catalog::SequenceMeta;
use cassie_catalog::FieldMeta;
use cassie_runtime::CassieError;
use cassie_storage::adapter::AddedColumnValues;

const ROW_SCAN_BATCH_SIZE: usize = 1024;

pub(super) enum AddedDefault<'a> {
    /// One value for every row, or none.
    Same(Option<serde_json::Value>),
    ByRow(RowDefault<'a>),
}

/// A default that is evaluated for each row.
pub(super) enum RowDefault<'a> {
    /// The next value of a sequence, which the column may own.
    Sequence {
        name: &'a str,
        owned: bool,
    },
    Function(&'a str),
    /// The expression of a generated column.
    Generated(&'a crate::catalog::FieldConstraint),
}

impl<'a> AddedDefault<'a> {
    pub(super) fn of_column(column: &NewColumn<'a>, session: Option<&CassieSession>) -> Self {
        let field = column.field;
        let own = || {
            column.constraints.iter().filter(move |constraint| {
                crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
            })
        };
        if let Some(constraint) = own().find(|constraint| constraint.generated.is_some()) {
            return Self::ByRow(RowDefault::Generated(constraint));
        }
        let sequence = own().find_map(|constraint| {
            Some(RowDefault::Sequence {
                name: constraint.default_sequence.as_deref()?,
                owned: constraint.default_sequence_owned.is_owned(),
            })
        });
        if let Some(sequence) = sequence {
            return Self::ByRow(sequence);
        }
        let Some(constraint) = own().next() else {
            return Self::Same(None);
        };
        if let Some(kind) =
            crate::catalog::column_defaults::json_default(constraint, column.data_type)
        {
            return Self::Same(match kind {
                cassie_sql::default_expression::JsonNullDefault::Sql => None,
                cassie_sql::default_expression::JsonNullDefault::Document => {
                    Some(serde_json::Value::Null)
                }
            });
        }
        match (&constraint.default_value, &constraint.default_expression) {
            (None, Some(expression))
                if crate::catalog::volatile_default_varies_by_row(expression) =>
            {
                Self::ByRow(RowDefault::Function(expression))
            }
            // The clock stands still for the statement.
            (None, Some(expression)) => Self::Same(crate::catalog::evaluate_volatile_default(
                expression,
                column.data_type,
                &Cassie::statement_clock(session),
            )),
            (value, _) => Self::Same(value.clone()),
        }
    }
}

impl RowDefault<'_> {
    /// A value for every row of `table` that `session` sees, in the order of
    /// the row ids. The caller holds the table's write gate.
    ///
    /// A sequence that the column owns is one of `created`. It is stored later,
    /// so that taking its values is no write. Values of any other sequence are
    /// taken in one update and stay taken, whatever becomes of the statement.
    pub(super) fn values(
        &self,
        cassie: &Cassie,
        session: Option<&CassieSession>,
        table: &str,
        column: &NewColumn<'_>,
        created: &mut [SequenceMeta],
    ) -> Result<AddedColumnValues, QueryError> {
        if let Self::Generated(constraint) = *self {
            return generated_values(cassie, session, table, column, constraint);
        }
        let ids = cassie
            .scan_documents_batched_for_session(session, table, ROW_SCAN_BATCH_SIZE)?
            .into_iter()
            .flatten()
            .map(|document| document.id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(AddedColumnValues::Same(None));
        }
        let field = FieldMeta::declared(
            column.field.to_string(),
            column.data_type.clone(),
            false,
            None,
        );
        let values = match *self {
            Self::Generated(_) => Vec::new(),
            Self::Sequence { name, owned } => {
                let name = cassie.midge.canonical_collection_name(name);
                let own = created.iter_mut().find(|sequence| sequence.name == name);
                let drawn = match own.filter(|_| owned) {
                    Some(sequence) => sequence.advance_by(ids.len()).map_err(CassieError::from)?,
                    None => cassie.advance_sequence(session, &name, |sequence| {
                        sequence.advance_by(ids.len())
                    })?,
                };
                Cassie::stored_sequence_values(&field, drawn)?
            }
            Self::Function(expression) => {
                let clock = Cassie::statement_clock(session);
                ids.iter()
                    .map(|_| {
                        let value = crate::catalog::evaluate_volatile_default(
                            expression,
                            column.data_type,
                            &clock,
                        );
                        Cassie::stored_field_value(&field, &value.unwrap_or_default())
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        cassie.check_added_domain_values(session, column.data_type, &values)?;
        Ok(AddedColumnValues::ByRow(
            ids.into_iter().zip(values).collect(),
        ))
    }
}

/// The value that the generated column `column` has in every row.
fn generated_values(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    column: &NewColumn<'_>,
    constraint: &crate::catalog::FieldConstraint,
) -> Result<AddedColumnValues, QueryError> {
    let mut schema = cassie
        .catalog
        .get_schema(table)
        .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
    // An earlier action of the statement can have added the column that it reads.
    crate::app::generated_columns::refuse_generated_sources(
        &crate::app::generated_columns::names(&cassie.catalog, table),
        constraint,
    )?;
    if !schema.fields.iter().any(|field| field.name == column.field) {
        schema.fields.push(FieldMeta::declared(
            column.field.to_string(),
            column.data_type.clone(),
            false,
            None,
        ));
    }
    let mut values = std::collections::BTreeMap::new();
    for document in cassie
        .scan_documents_batched_for_session(session, table, ROW_SCAN_BATCH_SIZE)?
        .into_iter()
        .flatten()
    {
        let Some(object) = document.payload.as_object() else {
            continue;
        };
        if let Some(value) = Cassie::generated_value(&schema, constraint, object)? {
            values.insert(document.id, value);
        }
    }
    let present = values.values().cloned().collect::<Vec<_>>();
    cassie.check_added_domain_values(session, column.data_type, &present)?;
    Ok(AddedColumnValues::ByRow(values))
}
