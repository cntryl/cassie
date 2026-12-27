use std::collections::BTreeSet;

use super::{Cassie, FieldConstraint};
use cassie_runtime::CassieError;
use cassie_storage::adapter::AddedColumnValues;

const CONSTRAINT_SCAN_BATCH_SIZE: usize = 1024;

/// The value every existing row receives when a column is added: the column
/// name and what its default gives each row.
#[derive(Clone, Copy)]
pub(crate) struct AddedColumnDefault<'a> {
    pub(crate) field: &'a str,
    pub(crate) data_type: &'a crate::types::DataType,
    pub(crate) values: &'a AddedColumnValues,
}

impl<'a> AddedColumnDefault<'a> {
    pub(crate) fn applies_to(self, field: &str) -> bool {
        crate::sql::ColumnIdentifierPath::same_stored_field(self.field, field)
    }

    /// The value of `field` in the row `id`, which `object` holds so far.
    pub(crate) fn value_for(
        added: Option<Self>,
        (id, object): (&str, &'a serde_json::Map<String, serde_json::Value>),
        field: &str,
    ) -> Option<&'a serde_json::Value> {
        match added.filter(|default| default.applies_to(field)) {
            Some(default) => default.values.of_row(id),
            None => object.get(field),
        }
    }
}

impl Cassie {
    /// Validates existing rows against newly added CHECK and NOT NULL constraints.
    pub(crate) fn validate_existing_check_and_not_null_rows(
        &self,
        session: Option<&super::CassieSession>,
        collection: &str,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        self.validate_existing_rows_after_added_column(session, collection, constraints, None)
    }

    /// Validates the rows that `session` sees against constraints, treating
    /// `added` as the value each row will hold for a column being added with a
    /// default. A single-column UNIQUE or PRIMARY KEY on that column fails when
    /// two rows would get the same non-null value.
    pub(crate) fn validate_existing_rows_after_added_column(
        &self,
        session: Option<&super::CassieSession>,
        collection: &str,
        constraints: &[FieldConstraint],
        added: Option<AddedColumnDefault<'_>>,
    ) -> Result<(), CassieError> {
        crate::sql::definition_guard::constraints(constraints)?;
        if constraints.iter().all(|constraint| {
            !constraint.primary_key && !constraint.not_null && constraint.check.is_none()
        }) && added.is_none_or(|default| default.values.are_null())
        {
            return Ok(());
        }
        let mut schema = self.catalog.get_schema(collection);
        if let Some((schema, added)) = schema.as_mut().zip(added) {
            // A CHECK reads the new column by its type as well.
            if !schema
                .fields
                .iter()
                .any(|field| added.applies_to(&field.name))
            {
                schema.fields.push(cassie_catalog::FieldMeta::declared(
                    added.field.to_owned(),
                    added.data_type.clone(),
                    false,
                    None,
                ));
            }
        }

        let mut keys = BTreeSet::new();
        for document in self
            .scan_documents_batched_for_session(session, collection, CONSTRAINT_SCAN_BATCH_SIZE)?
            .into_iter()
            .flatten()
        {
            let object = document.payload.as_object().ok_or_else(|| {
                CassieError::InvalidVector("document payload must be a JSON object".to_string())
            })?;
            let row = (document.id.as_str(), object);
            for constraint in constraints {
                let existing = AddedColumnDefault::value_for(added, row, &constraint.field);
                if (constraint.not_null || constraint.primary_key)
                    && super::field_value_is_sql_null(existing, schema.as_ref(), &constraint.field)
                {
                    let kind = if constraint.primary_key {
                        "PRIMARY KEY"
                    } else {
                        "NOT NULL"
                    };
                    let name = if constraint.primary_key {
                        constraint.primary_key_name.clone()
                    } else {
                        constraint.not_null_name.clone()
                    };
                    return Err(CassieError::NotNullViolation {
                        table: collection.to_string(),
                        column: constraint.field.clone(),
                        constraint: Some(name.unwrap_or_else(|| {
                            crate::catalog::generated_constraint_name(
                                collection,
                                &constraint.field,
                                kind,
                            )
                        })),
                    });
                }

                // The rows held no such value before, so only two values of the
                // new column can collide.
                if let Some(value) = existing.filter(|_| {
                    added.is_some_and(|default| default.applies_to(&constraint.field))
                        && crate::catalog::enforces_single_column_uniqueness(
                            constraint,
                            constraints,
                        )
                }) {
                    if !keys.insert(value.to_string()) {
                        return Err(CassieError::UniqueViolation {
                            table: collection.to_string(),
                            column: constraint.field.clone(),
                            constraint: constraint.unique_constraint_name(collection),
                            detail: Some(format!(
                                "{} is duplicated.",
                                cassie_runtime::key_text(&constraint.field, &[value])
                            )),
                        });
                    }
                }

                if let Some(check) = &constraint.check {
                    let value_of = |field: &str| AddedColumnDefault::value_for(added, row, field);
                    let field = &constraint.field;
                    if !Self::row_satisfies_check(schema.as_ref(), field, check, value_of)? {
                        return Err(CassieError::CheckViolation {
                            table: collection.to_string(),
                            column: check.field.clone(),
                            constraint: constraint.check_constraint_name(collection),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}
