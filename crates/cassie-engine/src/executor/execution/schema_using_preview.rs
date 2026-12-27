//! The table as the earlier actions of one `ALTER TABLE` leave it.
use std::collections::{BTreeMap, BTreeSet};

use super::super::schema_constraint_helpers::{
    name_composite_primary_key, name_constraints, reject_constraint_relation_name_collisions,
};
use super::PreparedUsing;
use crate::app::foreign_key_checks::ForeignKeyReferences;
use crate::app::Cassie;
use crate::catalog::{FieldConstraint, NotNullOwnership};
use crate::executor::QueryError;
use crate::sql::ast::AlterTableOperation;
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_catalog::CollectionSchema;
use cassie_ddl::lifecycle::field_constraint_set::mutate_field_constraint;
use cassie_runtime::CassieError;

/// The converted values of the columns that got another type so far, by column,
/// collection and row.
#[derive(Default)]
pub(in crate::executor::execution) struct Preserved(
    BTreeMap<String, BTreeMap<(String, String), serde_json::Value>>,
);

impl Preserved {
    /// Puts the converted values into a row that was read again.
    pub(super) fn restore(&self, payload: &mut serde_json::Value, collection: &str, id: &str) {
        let Some(object) = payload.as_object_mut() else {
            return;
        };
        for (field, rows) in &self.0 {
            if let Some(value) = rows.get(&(collection.to_owned(), id.to_owned())) {
                object.insert(field.clone(), value.clone());
            }
        }
    }

    pub(super) fn remember(
        &mut self,
        field: &str,
        collection: &str,
        rows: &[(String, serde_json::Value)],
    ) {
        let values = self.0.entry(field.to_owned()).or_default();
        for (id, payload) in rows {
            if let Some(value) = payload.get(field) {
                values.insert((collection.to_owned(), id.clone()), value.clone());
            }
        }
    }

    pub(super) fn remember_all(&mut self, table: &str, prepared: &PreparedUsing) {
        self.remember(&prepared.field, table, prepared.stored.as_slice());
        for (collection, rows) in &prepared.staged {
            self.remember(&prepared.field, collection, rows.as_slice());
        }
    }
}

pub(super) struct Preview<'a> {
    cassie: &'a Cassie,
    pub(super) table: &'a str,
    pub(super) schema: CollectionSchema,
    constraints: Vec<FieldConstraint>,
    pub(super) preserved: Preserved,
    /// The constant defaults of the added columns.
    defaults: BTreeMap<String, serde_json::Value>,
    /// The added columns whose default is computed for each row.
    deferred: BTreeSet<String>,
    /// The indexes that went together with their constraint.
    dropped_indexes: BTreeSet<String>,
    /// The foreign keys that the table had and whose columns keep their type.
    /// As in PostgreSQL, their values are not looked up again.
    kept_keys: BTreeSet<String>,
}

/// Whether `constraint` is a foreign key of `table` from or to its column `field`.
pub(super) fn key_joins(constraint: &FieldConstraint, table: &str, field: &str) -> bool {
    let referenced = constraint.foreign_key_refers_to(field)
        && constraint
            .references_table
            .as_deref()
            .is_some_and(|parent| crate::catalog::name_matches(parent, table));
    constraint.foreign_key_uses(field) || referenced
}

/// Takes the CHECKs of `field` from `retyped`, which has the same records of it.
pub(super) fn replace_checks(
    constraints: &mut [FieldConstraint],
    field: &str,
    retyped: &[FieldConstraint],
) {
    let own = constraints.iter_mut().filter(|constraint| {
        super::constraints::has_rule_of(constraint, field) && constraint.check.is_some()
    });
    for constraint in own {
        let next = retyped
            .iter()
            .find(|next| next.check_name == constraint.check_name);
        if let Some(next) = next {
            constraint.check.clone_from(&next.check);
        }
    }
}

impl<'a> Preview<'a> {
    pub(super) fn new(cassie: &'a Cassie, table: &'a str) -> Result<Self, QueryError> {
        let schema = cassie
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let constraints = cassie.catalog.get_constraints(table);
        let kept_keys = constraints
            .iter()
            .filter(|constraint| constraint.references_table.is_some())
            .map(|constraint| constraint.foreign_key_constraint_name(table))
            .collect();
        Ok(Self {
            cassie,
            table,
            schema,
            constraints,
            kept_keys,
            preserved: Preserved::default(),
            defaults: BTreeMap::new(),
            deferred: BTreeSet::new(),
            dropped_indexes: BTreeSet::new(),
        })
    }

    /// A row with the values that the actions so far give it.
    pub(super) fn row(
        &self,
        collection: &str,
        id: &str,
        mut payload: serde_json::Value,
    ) -> serde_json::Value {
        self.preserved.restore(&mut payload, collection, id);
        if let Some(object) = payload.as_object_mut() {
            for (field, value) in &self.defaults {
                let entry = object.entry(field.clone());
                entry.or_insert_with(|| value.clone());
            }
        }
        payload
    }

    /// Whether `payload` waits for no computed default.
    pub(super) fn has_every_default(&self, payload: &serde_json::Value) -> bool {
        self.deferred
            .iter()
            .all(|field| payload.get(field).is_some())
    }

    pub(super) fn check(&self, payload: &serde_json::Value) -> Result<(), QueryError> {
        Cassie::validate_row_constraints_in(
            Some(&self.schema),
            self.table,
            payload,
            &self.constraints,
        )
        .map_err(QueryError::from)
    }

    /// The foreign keys whose values have to be looked up.
    pub(super) fn changed_keys(&self) -> Vec<FieldConstraint> {
        let mut keys = self.constraints.clone();
        keys.retain(|constraint| {
            constraint.references_table.is_some()
                && !constraint.foreign_key_not_valid()
                && !self
                    .kept_keys
                    .contains(&constraint.foreign_key_constraint_name(self.table))
        });
        keys
    }

    pub(super) fn collect(
        &self,
        payload: &serde_json::Value,
        keys: &[FieldConstraint],
        references: &mut ForeignKeyReferences,
    ) -> Result<(), QueryError> {
        references
            .collect(self.table, keys, payload, Some(&self.schema))
            .map_err(QueryError::from)
    }

    /// Gives `field` a new type, with `constraints` as its rules on that type.
    pub(super) fn retype(
        &mut self,
        field: &str,
        data_type: &DataType,
        constraints: &[FieldConstraint],
    ) {
        replace_checks(&mut self.constraints, field, constraints);
        for key in &self.constraints {
            if key_joins(key, self.table, field) {
                self.kept_keys
                    .remove(&key.foreign_key_constraint_name(self.table));
            }
        }
        let mut fields = self.schema.fields.iter_mut();
        if let Some(column) =
            fields.find(|column| ColumnIdentifierPath::same_stored_field(&column.name, field))
        {
            column.data_type.clone_from(data_type.flattened());
            column.domain = data_type.domain().cloned();
        }
    }

    pub(super) fn apply(&mut self, operation: &AlterTableOperation) -> Result<(), QueryError> {
        match operation {
            AlterTableOperation::AddColumn {
                field,
                data_type,
                constraints,
                ..
            } => self.add_column(field, data_type, constraints),
            AlterTableOperation::AddConstraint { constraints } => {
                let mut additions = constraints.clone();
                name_composite_primary_key(self.table, &mut additions);
                let additions = self.named(additions)?;
                crate::catalog::merge_constraint_set(&mut self.constraints, additions);
                Ok(())
            }
            AlterTableOperation::DropConstraint { name, if_exists } => {
                self.drop_constraint(name, *if_exists);
                Ok(())
            }
            AlterTableOperation::DropColumn { field, .. } => {
                self.drop_column(field);
                Ok(())
            }
            AlterTableOperation::AlterColumnSetNotNull { field } => {
                mutate_field_constraint(&mut self.constraints, field, |constraint| {
                    constraint.not_null = true;
                    constraint.not_null_ownership = constraint.not_null_ownership.with_explicit();
                });
                Ok(())
            }
            AlterTableOperation::AlterColumnDropNotNull { field } => {
                self.drop_not_null(field);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `additions` with their names, none of which is taken.
    fn named(
        &self,
        mut additions: Vec<FieldConstraint>,
    ) -> Result<Vec<FieldConstraint>, QueryError> {
        name_constraints(self.table, &self.constraints, &mut additions)?;
        reject_constraint_relation_name_collisions(
            self.cassie,
            self.table,
            &self.constraints,
            &additions,
            &self.dropped_indexes,
        )?;
        Ok(additions)
    }

    fn add_column(
        &mut self,
        field: &str,
        data_type: &DataType,
        constraints: &[FieldConstraint],
    ) -> Result<(), QueryError> {
        let additions = self.named(constraints.to_vec())?;
        self.schema.fields.push(cassie_catalog::FieldMeta::declared(
            field.to_owned(),
            data_type.clone(),
            false,
            None,
        ));
        let mut own = additions.iter().filter(|added| added.field == field);
        if own.clone().any(|added| {
            added.default_sequence.is_some()
                || added.default_expression.is_some()
                || added.generated.is_some()
        }) {
            self.deferred.insert(field.to_owned());
        }
        if let Some(value) = own.next().and_then(|added| added.default_value.clone()) {
            self.defaults.insert(field.to_owned(), value);
        }
        crate::catalog::merge_constraint_set(&mut self.constraints, additions);
        Ok(())
    }

    fn drop_not_null(&mut self, field: &str) {
        mutate_field_constraint(&mut self.constraints, field, |constraint| {
            constraint.not_null = false;
            constraint.not_null_ownership = NotNullOwnership::None;
        });
    }

    fn drop_constraint(&mut self, name: &str, if_exists: bool) {
        use cassie_ddl::constraint_lifecycle as lifecycle;
        let not_null = lifecycle::not_null_constraint_column(self.table, &self.constraints, name);
        if let Some(field) = not_null.map(str::to_owned) {
            self.drop_not_null(&field);
            return;
        }
        let index = lifecycle::constraint_index_name(self.table, &self.constraints, name);
        // The action itself reports a missing constraint.
        if let Ok(Some(plan)) =
            lifecycle::plan_constraint_drop(self.table, self.constraints.clone(), name, if_exists)
        {
            self.constraints = plan.remaining_constraints;
            self.dropped_indexes.extend(index);
        }
    }

    fn drop_column(&mut self, field: &str) {
        let is_dropped = |column: &str| ColumnIdentifierPath::same_stored_field(column, field);
        let indexes = self.constraints.iter().filter_map(|constraint| {
            let name = constraint
                .unique_name
                .as_ref()
                .or(constraint.primary_key_name.as_ref())?;
            is_dropped(&constraint.field).then(|| name.clone())
        });
        self.dropped_indexes.extend(indexes.collect::<Vec<_>>());
        self.schema
            .fields
            .retain(|column| !is_dropped(&column.name));
        cassie_ddl::constraint_lifecycle::drop_column_constraints(field, &mut self.constraints);
        self.deferred.retain(|column| !is_dropped(column));
        self.defaults.remove(field);
    }
}
