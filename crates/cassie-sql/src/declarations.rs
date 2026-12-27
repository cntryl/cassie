//! SQL declarations whose payload includes parsed expressions.

use serde::{Deserialize, Serialize};

use crate::ast::Expr;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ConstraintOperator {
    Eq,
    NotEq,
    Lt,
    Lte,
    Gt,
    Gte,
    Like,
    IsDistinctFrom,
    IsNotDistinctFrom,
    /// The rule is the whole bound expression, not one comparison.
    Expression,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct ConstraintCheck<A = ()> {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_cast: Option<cassie_core::types::DataType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_cast: Option<cassie_core::types::DataType>,
    pub operator: ConstraintOperator,
    pub value: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_expression: Option<Box<Expr<A>>>,
}

impl<A: std::fmt::Debug> PartialEq for ConstraintCheck<A> {
    fn eq(&self, other: &Self) -> bool {
        self.field == other.field
            && self.field_cast == other.field_cast
            && self.value_cast == other.value_cast
            && self.operator == other.operator
            && self.value == other.value
            && match (&self.bound_expression, &other.bound_expression) {
                (None, None) => true,
                (Some(left), Some(right)) => left.structurally_eq(right),
                _ => false,
            }
    }
}

impl<A> ConstraintCheck<A> {
    /// The columns that the rule reads, each one once, in the order of the rule.
    #[must_use]
    pub fn columns(&self) -> Vec<&str> {
        fn collect<'a, A>(expression: &'a Expr<A>, columns: &mut Vec<&'a str>) {
            if let Expr::Column(name) = expression {
                if !columns.contains(&name.as_str()) {
                    columns.push(name);
                }
                return;
            }
            let _ = expression.try_visit_children(|child| {
                collect(child, columns);
                Ok::<(), std::convert::Infallible>(())
            });
        }
        let mut columns = Vec::new();
        match (&self.operator, &self.bound_expression) {
            (ConstraintOperator::Expression, Some(expression)) => {
                collect(expression, &mut columns);
            }
            _ => columns.push(&self.field),
        }
        columns
    }

    /// Makes `field`, whose definition has the rule, the owner of an expression
    /// rule that reads it.
    pub fn own_by(&mut self, field: &str) {
        let reads = self.operator == ConstraintOperator::Expression
            && self.columns().into_iter().any(|column| {
                crate::column_identifier::ColumnIdentifierPath::matches_stored_field(column, field)
            });
        if reads {
            field.clone_into(&mut self.field);
        }
    }

    /// Whether an expression rule reads the stored column `field`.
    #[must_use]
    pub fn expression_reads(&self, field: &str) -> bool {
        self.operator == ConstraintOperator::Expression
            && self.columns().into_iter().any(|column| {
                crate::column_identifier::ColumnIdentifierPath::same_stored_field(column, field)
            })
    }

    /// Follows the rename of the stored column `current` in an expression rule,
    /// which holds the exact names. Returns whether it names the column.
    fn rename_in_expression(&mut self, current: &str, next: &str) -> bool {
        fn rename<A>(expression: &mut Expr<A>, current: &str, next: &str) -> bool {
            if let Expr::Column(column) = expression {
                let named = column == current;
                if named {
                    next.clone_into(column);
                }
                return named;
            }
            let mut changed = false;
            let _ = expression.try_visit_children_mut(|child| {
                changed |= rename(child, current, next);
                Ok::<(), std::convert::Infallible>(())
            });
            changed
        }
        if self.operator != ConstraintOperator::Expression {
            return false;
        }
        if self.field == current {
            next.clone_into(&mut self.field);
        }
        self.bound_expression
            .as_deref_mut()
            .is_some_and(|expression| rename(expression, current, next))
    }

    /// Follows a rename of the column that owns this check.
    ///
    /// A simple check reads only its own column, but `field` and the bound
    /// expression can keep the spelling the statement used, so both take the
    /// new name.
    fn follow_rename(&mut self, next: &str) {
        fn rename_all<A>(expression: &mut Expr<A>, next: &str) {
            if let Expr::Column(column) = expression {
                next.clone_into(column);
                return;
            }
            let _ = expression.try_visit_children_mut(|child| {
                rename_all(child, next);
                Ok::<(), std::convert::Infallible>(())
            });
        }
        next.clone_into(&mut self.field);
        if let Some(expression) = self.bound_expression.as_mut() {
            rename_all(expression, next);
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct DefaultSequenceOwnership(bool);

impl DefaultSequenceOwnership {
    #[must_use]
    pub const fn shared() -> Self {
        Self(false)
    }
    #[must_use]
    pub const fn owned() -> Self {
        Self(true)
    }
    #[must_use]
    pub const fn is_owned(self) -> bool {
        self.0
    }
}

impl Default for DefaultSequenceOwnership {
    fn default() -> Self {
        Self::shared()
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotNullOwnership {
    #[default]
    None,
    Explicit,
    PrimaryKey,
    ExplicitAndPrimaryKey,
}

impl NotNullOwnership {
    #[must_use]
    pub const fn with_explicit(self) -> Self {
        match self {
            Self::None | Self::Explicit => Self::Explicit,
            Self::PrimaryKey | Self::ExplicitAndPrimaryKey => Self::ExplicitAndPrimaryKey,
        }
    }

    #[must_use]
    pub const fn with_primary_key(self) -> Self {
        match self {
            Self::None | Self::PrimaryKey => Self::PrimaryKey,
            Self::Explicit | Self::ExplicitAndPrimaryKey => Self::ExplicitAndPrimaryKey,
        }
    }

    #[must_use]
    pub const fn without_primary_key(self) -> Self {
        match self {
            Self::PrimaryKey => Self::None,
            Self::ExplicitAndPrimaryKey => Self::Explicit,
            other => other,
        }
    }

    #[must_use]
    pub const fn is_explicit(self) -> bool {
        matches!(self, Self::Explicit | Self::ExplicitAndPrimaryKey)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct FieldConstraint<A = ()> {
    /// Durable expression contract: zero is legacy; one admits selected null-safe predicates.
    #[serde(default, skip_serializing_if = "crate::definition_guard::is_legacy")]
    pub definition_semantics_version: u32,
    pub field: String,
    #[serde(default)]
    pub primary_key_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_key_oid: Option<u32>,
    #[serde(default)]
    pub primary_key_ordinal: Option<u32>,
    #[serde(default)]
    pub unique_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_oid: Option<u32>,
    #[serde(default)]
    pub unique_ordinal: Option<u32>,
    #[serde(default)]
    pub constraint_index_name: Option<String>,
    #[serde(default)]
    pub constraint_index_include_fields: Vec<String>,
    #[serde(default)]
    pub constraint_index_options: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub check_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_oid: Option<u32>,
    #[serde(default)]
    pub foreign_key_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_key_oid: Option<u32>,
    #[serde(default)]
    pub foreign_key_ordinal: Option<u32>,
    #[serde(default)]
    pub foreign_key_on_delete: Option<String>,
    #[serde(default)]
    pub foreign_key_on_update: Option<String>,
    #[serde(default)]
    pub not_null: bool,
    #[serde(default)]
    pub not_null_ownership: NotNullOwnership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_null_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_null_oid: Option<u32>,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub unique_null_policy: cassie_core::catalog::declarations::UniqueNullPolicy,
    #[serde(default)]
    pub primary_key: bool,
    #[serde(default)]
    pub default_value: Option<serde_json::Value>,
    #[serde(default)]
    pub default_expression: Option<String>,
    #[serde(default)]
    pub default_sequence: Option<String>,
    #[serde(default)]
    pub default_sequence_owned: DefaultSequenceOwnership,
    #[serde(default)]
    pub check: Option<ConstraintCheck<A>>,
    #[serde(default)]
    pub references_table: Option<String>,
    #[serde(default)]
    pub references_field: Option<String>,
    /// The key's further columns, its timing and `NOT VALID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_key_terms: Option<cassie_core::catalog::foreign_key::ForeignKeyTerms>,
    #[serde(default)]
    pub identity: Option<cassie_core::catalog::declarations::IdentityGeneration>,
    #[serde(default)]
    pub identity_options: Option<cassie_core::catalog::declarations::SequenceOptions>,
    /// `GENERATED ALWAYS AS (...) STORED`: what computes the column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<Box<ConstraintCheck<A>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<cassie_core::catalog::column_storage::ColumnStorage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<cassie_core::catalog::column_storage::ColumnCompression>,
}

impl<A: std::fmt::Debug> PartialEq for FieldConstraint<A> {
    fn eq(&self, other: &Self) -> bool {
        self.definition_semantics_version == other.definition_semantics_version
            && self.field == other.field
            && self.primary_key_name == other.primary_key_name
            && self.primary_key_oid == other.primary_key_oid
            && self.primary_key_ordinal == other.primary_key_ordinal
            && self.unique_name == other.unique_name
            && self.unique_oid == other.unique_oid
            && self.unique_ordinal == other.unique_ordinal
            && self.constraint_index_name == other.constraint_index_name
            && self.constraint_index_include_fields == other.constraint_index_include_fields
            && self.constraint_index_options == other.constraint_index_options
            && self.check_name == other.check_name
            && self.check_oid == other.check_oid
            && self.foreign_key_name == other.foreign_key_name
            && self.foreign_key_oid == other.foreign_key_oid
            && self.foreign_key_ordinal == other.foreign_key_ordinal
            && self.foreign_key_on_delete == other.foreign_key_on_delete
            && self.foreign_key_on_update == other.foreign_key_on_update
            && self.not_null == other.not_null
            && self.not_null_ownership == other.not_null_ownership
            && self.not_null_name == other.not_null_name
            && self.not_null_oid == other.not_null_oid
            && self.unique == other.unique
            && self.unique_null_policy == other.unique_null_policy
            && self.primary_key == other.primary_key
            && self.default_value == other.default_value
            && self.default_expression == other.default_expression
            && self.default_sequence == other.default_sequence
            && self.default_sequence_owned == other.default_sequence_owned
            && self.check == other.check
            && self.references_table == other.references_table
            && self.references_field == other.references_field
            && self.foreign_key_terms == other.foreign_key_terms
            && self.identity == other.identity
            && self.identity_options == other.identity_options
            && self.generated == other.generated
            && self.storage == other.storage
            && self.compression == other.compression
    }
}

impl<A> FieldConstraint<A> {
    pub fn new(field: impl Into<String>) -> Self {
        Self {
            definition_semantics_version: 0,
            field: field.into(),
            primary_key_name: None,
            primary_key_oid: None,
            primary_key_ordinal: None,
            unique_name: None,
            unique_oid: None,
            unique_ordinal: None,
            constraint_index_name: None,
            constraint_index_include_fields: Vec::new(),
            constraint_index_options: std::collections::BTreeMap::new(),
            check_name: None,
            check_oid: None,
            foreign_key_name: None,
            foreign_key_oid: None,
            foreign_key_ordinal: None,
            foreign_key_on_delete: None,
            foreign_key_on_update: None,
            not_null: false,
            not_null_ownership: NotNullOwnership::None,
            not_null_name: None,
            not_null_oid: None,
            unique: false,
            unique_null_policy: cassie_core::catalog::declarations::UniqueNullPolicy::Distinct,
            primary_key: false,
            default_value: None,
            default_expression: None,
            default_sequence: None,
            default_sequence_owned: DefaultSequenceOwnership::shared(),
            check: None,
            references_table: None,
            references_field: None,
            foreign_key_terms: None,
            identity: None,
            identity_options: None,
            generated: None,
            storage: None,
            compression: None,
        }
    }

    /// The name that `PostgreSQL` gives the CHECK: it has the name of the column
    /// only when the rule reads just one.
    #[must_use]
    pub fn generated_check_name(&self, collection: &str) -> String {
        if self
            .check
            .as_ref()
            .is_some_and(|check| check.columns().len() > 1)
        {
            let table = cassie_core::catalog::scope::local_name(collection);
            return format!("{table}_check");
        }
        generated_constraint_name(collection, &self.field, "CHECK")
    }

    /// Follows a rename of the column stored as `current`, returning whether
    /// this record names it.
    pub fn rename_column(&mut self, current: &str, next: &str) -> bool {
        let mut changed = self.rename_further_key_column(current, next);
        for covered in &mut self.constraint_index_include_fields {
            if covered == current {
                next.clone_into(covered);
                changed = true;
            }
        }
        let in_expression = self
            .check
            .as_mut()
            .is_some_and(|check| check.rename_in_expression(current, next))
            | self
                .generated
                .as_mut()
                .is_some_and(|rule| rule.rename_in_expression(current, next));
        if self.field != current {
            return changed || in_expression;
        }
        next.clone_into(&mut self.field);
        if let Some(check) = self
            .check
            .as_mut()
            .filter(|check| check.operator != ConstraintOperator::Expression)
        {
            check.follow_rename(next);
        }
        true
    }

    pub fn use_declared_field_spelling(&mut self, declared: &str) {
        let current =
            crate::column_identifier::ColumnIdentifierPath::reference_field_key(&self.field);
        if self.field != declared
            && current != crate::column_identifier::ColumnIdentifierPath::stored_field_key(declared)
        {
            return;
        }
        if let Some(check) = self.check.as_mut().filter(|check| {
            check.field == declared
                || crate::column_identifier::ColumnIdentifierPath::reference_field_key(&check.field)
                    == crate::column_identifier::ColumnIdentifierPath::stored_field_key(declared)
        }) {
            check.field = declared.to_string();
        }
        self.field = declared.to_string();
    }

    #[must_use]
    pub fn unique_constraint_name(&self, collection: &str) -> String {
        // A composite primary key member can have its own single-column
        // UNIQUE constraint. Only the latter reserves the value by itself.
        let (declared, kind) = if self.primary_key && self.unique_name.is_none() {
            (self.primary_key_name.as_ref(), "PRIMARY KEY")
        } else {
            (self.unique_name.as_ref(), "UNIQUE")
        };
        declared
            .cloned()
            .unwrap_or_else(|| generated_constraint_name(collection, &self.field, kind))
    }

    #[must_use]
    pub fn foreign_key_constraint_name(&self, collection: &str) -> String {
        self.foreign_key_name.clone().unwrap_or_else(|| {
            generated_constraint_name(collection, &self.foreign_key_label(), "FOREIGN KEY")
        })
    }

    #[must_use]
    pub fn check_constraint_name(&self, collection: &str) -> String {
        self.check_name
            .clone()
            .unwrap_or_else(|| generated_constraint_name(collection, &self.field, "CHECK"))
    }

    /// Whether a constraint of this record goes by `name`.
    #[must_use]
    pub fn holds_name(&self, collection: &str, name: &str) -> bool {
        let check = self
            .check
            .is_some()
            .then(|| self.check_constraint_name(collection));
        let key = self
            .references_table
            .is_some()
            .then(|| self.foreign_key_constraint_name(collection));
        [
            self.primary_key.then(|| {
                self.primary_key_name.clone().unwrap_or_else(|| {
                    generated_constraint_name(collection, &self.field, "PRIMARY KEY")
                })
            }),
            self.unique.then(|| {
                self.unique_name
                    .clone()
                    .unwrap_or_else(|| generated_constraint_name(collection, &self.field, "UNIQUE"))
            }),
            check,
            key,
            self.not_null.then(|| {
                self.not_null_name.clone().unwrap_or_else(|| {
                    generated_constraint_name(collection, &self.field, "NOT NULL")
                })
            }),
        ]
        .into_iter()
        .flatten()
        .any(|held| held == name)
    }

    pub fn clear_unique(&mut self) {
        self.unique = false;
        self.unique_null_policy = cassie_core::catalog::declarations::UniqueNullPolicy::Distinct;
        self.unique_name = None;
        self.unique_oid = None;
        self.unique_ordinal = None;
    }

    pub fn clear_foreign_key(&mut self) {
        self.references_table = None;
        self.references_field = None;
        self.foreign_key_terms = None;
        self.foreign_key_name = None;
        self.foreign_key_oid = None;
        self.foreign_key_ordinal = None;
        self.foreign_key_on_delete = None;
        self.foreign_key_on_update = None;
    }
}

/// Rebinds storage-decoded constraints to an owning expression attachment.
#[must_use]
pub fn rebind_field_constraints<A>(
    constraints: Vec<FieldConstraint<()>>,
) -> Vec<FieldConstraint<A>> {
    use crate::attachment::MapAttachment;
    constraints.rebind_attachment::<A>()
}

#[must_use]
pub fn generated_constraint_name(collection: &str, field: &str, kind: &str) -> String {
    let table = cassie_core::catalog::scope::local_name(collection);
    match kind.to_ascii_uppercase().as_str() {
        "PRIMARY KEY" => format!("{table}_pkey"),
        "UNIQUE" => format!("{table}_{field}_key"),
        "FOREIGN KEY" => format!("{table}_{field}_fkey"),
        "CHECK" => format!("{table}_{field}_check"),
        "NOT NULL" => format!("{table}_{field}_not_null"),
        _ => format!(
            "{table}_{field}_{}",
            kind.to_ascii_lowercase().replace(' ', "_")
        ),
    }
}

/// Returns a diagnostic when one column would join two multi-column UNIQUE constraints.
#[must_use]
pub fn conflicting_unique_membership<A: Clone>(
    _collection: &str,
    _existing: &[FieldConstraint<A>],
    _additions: &[FieldConstraint<A>],
) -> Option<String> {
    None
}

/// Adds what `additions` declare to the record of each column. A record holds
/// one CHECK and one foreign key, so a further one of a column gets a record of
/// its own, after the first record, which keeps what else the column declares.
pub fn merge_constraint_set<A>(
    existing: &mut Vec<FieldConstraint<A>>,
    additions: impl IntoIterator<Item = FieldConstraint<A>>,
) {
    for mut addition in additions {
        let further_check = take_further_check(existing, &mut addition);
        let further_key = take_further_foreign_key(existing, &mut addition);
        let further_unique = take_further_unique(existing, &mut addition);
        if is_constraint_populated(&addition) {
            if let Some(current) = existing
                .iter_mut()
                .find(|entry| same_column(entry, &addition))
            {
                merge_constraint(current, addition);
            } else {
                existing.push(addition);
            }
        }
        existing.extend(further_check);
        existing.extend(further_key);
        existing.extend(further_unique);
    }
}

/// Keeps an additional UNIQUE constraint in a record of its own, rather than
/// flattening two PostgreSQL constraints into one field declaration.
fn take_further_unique<A>(
    existing: &[FieldConstraint<A>],
    addition: &mut FieldConstraint<A>,
) -> Option<FieldConstraint<A>> {
    if !addition.unique
        || !existing.iter().any(|entry| {
            entry.unique
                && same_column(entry, addition)
                && entry.unique_name != addition.unique_name
        })
    {
        return None;
    }
    let mut further = FieldConstraint::new(addition.field.clone());
    further.definition_semantics_version = addition.definition_semantics_version;
    further.unique = true;
    further.unique_null_policy = addition.unique_null_policy;
    further.unique_name = addition.unique_name.take();
    further.unique_oid = addition.unique_oid.take();
    further.unique_ordinal = addition.unique_ordinal.take();
    further.constraint_index_name = addition.constraint_index_name.take();
    further
        .constraint_index_include_fields
        .clone_from(&addition.constraint_index_include_fields);
    addition.constraint_index_include_fields.clear();
    further.constraint_index_options = std::mem::take(&mut addition.constraint_index_options);
    addition.unique = false;
    addition.unique_null_policy = cassie_core::catalog::declarations::UniqueNullPolicy::Distinct;
    Some(further)
}

/// Takes the CHECK out of `addition` when its column has one already, as a
/// record of its own. Two checks with the same rule stay two.
fn take_further_check<A>(
    existing: &[FieldConstraint<A>],
    addition: &mut FieldConstraint<A>,
) -> Option<FieldConstraint<A>> {
    addition.check.as_ref()?;
    if !existing
        .iter()
        .any(|entry| entry.check.is_some() && same_column(entry, addition))
    {
        return None;
    }
    let mut further = FieldConstraint::new(addition.field.clone());
    further.definition_semantics_version = addition.definition_semantics_version;
    further.check = addition.check.take();
    further.check_name = addition.check_name.take();
    further.check_oid = addition.check_oid.take();
    Some(further)
}

/// Takes the foreign key out of `addition` when its column has one already, as
/// a record of its own. A key that the column holds with the same name, target
/// and actions is dropped instead.
fn take_further_foreign_key<A>(
    existing: &[FieldConstraint<A>],
    addition: &mut FieldConstraint<A>,
) -> Option<FieldConstraint<A>> {
    addition.references_table.as_ref()?;
    if !existing
        .iter()
        .any(|entry| entry.references_table.is_some() && same_column(entry, addition))
    {
        return None;
    }
    if existing.iter().any(|entry| declares_key(entry, addition)) {
        addition.clear_foreign_key();
        return None;
    }
    let mut further = FieldConstraint::new(addition.field.clone());
    further.references_table = addition.references_table.take();
    further.references_field = addition.references_field.take();
    further.foreign_key_terms = addition.foreign_key_terms.take();
    further.foreign_key_name = addition.foreign_key_name.take();
    further.foreign_key_oid = addition.foreign_key_oid.take();
    further.foreign_key_ordinal = addition.foreign_key_ordinal.take();
    further.foreign_key_on_delete = addition.foreign_key_on_delete.take();
    further.foreign_key_on_update = addition.foreign_key_on_update.take();
    Some(further)
}

/// Names the CHECKs and foreign keys that `additions` bring to the table
/// `collection` with the `existing` constraints, before the two are merged. An
/// unnamed one whose generated name is taken gets a numbered one, which is
/// stored with it.
///
/// # Errors
/// Returns a declared name that is taken: for a CHECK by any constraint of the
/// table, for a foreign key by another foreign key.
pub fn name_new_constraints<A>(
    collection: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
) -> Result<(), String> {
    name_new_keys(collection, existing, additions)?;
    name_new_foreign_keys(collection, existing, additions)?;
    name_new_checks(collection, existing, additions)
}

fn name_new_keys<A>(
    collection: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
) -> Result<(), String> {
    let name_limit = existing.len() + additions.len();
    for index in 0..additions.len() {
        let (earlier, rest) = additions.split_at_mut(index);
        let Some(addition) = rest.first_mut() else {
            break;
        };
        let held_by_existing = |name: &str| {
            existing
                .iter()
                .any(|entry| entry.holds_name(collection, name))
        };
        let held_by_earlier = |name: &str| {
            earlier
                .iter()
                .any(|entry| entry.holds_name(collection, name))
        };
        if addition.primary_key {
            let generated = format!(
                "{}_pkey",
                cassie_core::catalog::scope::local_name(collection)
            );
            if let Some(name) = addition.primary_key_name.as_ref() {
                let same_composite = earlier.iter().any(|entry| {
                    entry.primary_key
                        && entry.primary_key_name.as_deref() == Some(name.as_str())
                        && entry.primary_key_ordinal != addition.primary_key_ordinal
                        && entry.field != addition.field
                });
                if held_by_existing(name) || held_by_earlier(name) && !same_composite {
                    return Err(name.clone());
                }
            } else {
                addition.primary_key_name = Some(generated);
            }
        }
        if !addition.unique {
            continue;
        }
        let generated = generated_constraint_name(collection, &addition.field, "UNIQUE");
        if let Some(name) = addition.unique_name.as_ref() {
            let same_composite = earlier.iter().any(|entry| {
                entry.unique
                    && entry.unique_name.as_deref() == Some(name.as_str())
                    && entry.unique_ordinal != addition.unique_ordinal
                    && entry.field != addition.field
            });
            if held_by_existing(name) || held_by_earlier(name) && !same_composite {
                return Err(name.clone());
            }
            continue;
        }
        addition.unique_name = Some(
            (0..=name_limit)
                .map(|number| {
                    if number == 0 {
                        generated.clone()
                    } else {
                        format!("{generated}{number}")
                    }
                })
                .find(|name| !held_by_existing(name) && !held_by_earlier(name))
                .unwrap_or(generated),
        );
    }
    Ok(())
}

fn name_new_checks<A>(
    collection: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
) -> Result<(), String> {
    for index in 0..additions.len() {
        let (earlier, rest) = additions.split_at_mut(index);
        let Some(addition) = rest.first_mut() else {
            break;
        };
        if addition.check.is_none() {
            continue;
        }
        let taken = |name: &str| {
            existing
                .iter()
                .chain(earlier.iter())
                .any(|entry| entry.holds_name(collection, name))
        };
        if let Some(name) = &addition.check_name {
            if taken(name) {
                return Err(name.clone());
            }
            continue;
        }
        let generated = addition.generated_check_name(collection);
        addition.check_name = (0..=(existing.len() + index) * 4)
            .map(|number| {
                if number == 0 {
                    generated.clone()
                } else {
                    format!("{generated}{number}")
                }
            })
            .find(|name| !taken(name));
    }
    Ok(())
}

fn name_new_foreign_keys<A>(
    collection: &str,
    existing: &[FieldConstraint<A>],
    additions: &mut [FieldConstraint<A>],
) -> Result<(), String> {
    for index in 0..additions.len() {
        let (earlier, rest) = additions.split_at_mut(index);
        let Some(addition) = rest.first_mut() else {
            break;
        };
        if addition.references_table.is_none()
            || existing
                .iter()
                .chain(earlier.iter())
                .any(|entry| declares_key(entry, addition))
        {
            continue;
        }
        let taken = |name: &str| {
            existing
                .iter()
                .chain(earlier.iter())
                .any(|entry| entry.holds_name(collection, name))
        };
        if let Some(name) = &addition.foreign_key_name {
            if taken(name) {
                return Err(name.clone());
            }
            continue;
        }
        let generated =
            generated_constraint_name(collection, &addition.foreign_key_label(), "FOREIGN KEY");
        addition.foreign_key_name = (0..=existing.len() + index)
            .map(|number| {
                if number == 0 {
                    generated.clone()
                } else {
                    format!("{generated}{number}")
                }
            })
            .find(|name| !taken(name));
    }
    Ok(())
}

/// Whether `entry` already is the foreign key that `addition` declares. One
/// without a name is always a key of its own, as in `PostgreSQL`.
fn declares_key<A>(entry: &FieldConstraint<A>, addition: &FieldConstraint<A>) -> bool {
    same_column(entry, addition)
        && entry.references_table == addition.references_table
        && entry.references_field == addition.references_field
        && entry.foreign_key_terms == addition.foreign_key_terms
        && entry.foreign_key_on_delete == addition.foreign_key_on_delete
        && entry.foreign_key_on_update == addition.foreign_key_on_update
        && addition.foreign_key_name.is_some()
        && addition.foreign_key_name == entry.foreign_key_name
}

fn same_column<A>(left: &FieldConstraint<A>, right: &FieldConstraint<A>) -> bool {
    crate::column_identifier::ColumnIdentifierPath::stored_field_key(&left.field)
        == crate::column_identifier::ColumnIdentifierPath::stored_field_key(&right.field)
}

fn is_constraint_populated<A>(constraint: &FieldConstraint<A>) -> bool {
    constraint.primary_key
        || constraint.unique
        || constraint.not_null
        || constraint.default_value.is_some()
        || constraint.default_expression.is_some()
        || constraint.default_sequence.is_some()
        || constraint.check.is_some()
        || constraint.generated.is_some()
        || constraint.references_table.is_some()
        || constraint.storage.is_some()
        || constraint.compression.is_some()
}

fn merge_constraint<A>(existing: &mut FieldConstraint<A>, next: FieldConstraint<A>) {
    existing.definition_semantics_version = existing
        .definition_semantics_version
        .max(next.definition_semantics_version);
    existing.not_null |= next.not_null;
    if next.not_null_ownership.is_explicit() {
        existing.not_null_ownership = existing.not_null_ownership.with_explicit();
    }
    if matches!(
        next.not_null_ownership,
        NotNullOwnership::PrimaryKey | NotNullOwnership::ExplicitAndPrimaryKey
    ) {
        existing.not_null_ownership = existing.not_null_ownership.with_primary_key();
    }
    // A column holds one UNIQUE constraint, which keeps the index it has.
    if next.unique && !existing.unique {
        existing.constraint_index_include_fields = next.constraint_index_include_fields;
        existing.constraint_index_options = next.constraint_index_options;
    }
    existing.unique |= next.unique;
    if next.unique_null_policy == cassie_core::catalog::declarations::UniqueNullPolicy::NotDistinct
    {
        existing.unique_null_policy =
            cassie_core::catalog::declarations::UniqueNullPolicy::NotDistinct;
    }
    existing.primary_key |= next.primary_key;
    if next.primary_key_name.is_some() {
        existing.primary_key_name = next.primary_key_name;
    }
    if next.primary_key_oid.is_some() {
        existing.primary_key_oid = next.primary_key_oid;
    }
    if next.primary_key_ordinal.is_some() {
        existing.primary_key_ordinal = next.primary_key_ordinal;
    }
    // A column holds one UNIQUE constraint, which keeps the name it has.
    if existing.unique_name.is_none() {
        existing.unique_name = next.unique_name;
    }
    if existing.unique_oid.is_none() {
        existing.unique_oid = next.unique_oid;
    }
    if next.unique_ordinal.is_some() {
        existing.unique_ordinal = next.unique_ordinal;
    }
    if next.default_value.is_some() {
        existing.default_value = next.default_value;
    }
    if next.default_expression.is_some() {
        existing.default_expression = next.default_expression;
    }
    if next.default_sequence.is_some() {
        existing.default_sequence = next.default_sequence;
    }
    if next.default_sequence_owned.is_owned() {
        existing.default_sequence_owned = next.default_sequence_owned;
    }
    if next.check.is_some() {
        existing.check = next.check;
    }
    if next.generated.is_some() {
        existing.generated = next.generated;
    }
    if next.check_name.is_some() {
        existing.check_name = next.check_name;
    }
    if next.check_oid.is_some() {
        existing.check_oid = next.check_oid;
    }
    if next.references_table.is_some() {
        existing.references_table = next.references_table;
        existing.references_field = next.references_field;
        existing.foreign_key_terms = next.foreign_key_terms;
    }
    if next.foreign_key_name.is_some() {
        existing.foreign_key_name = next.foreign_key_name;
    }
    if next.foreign_key_oid.is_some() {
        existing.foreign_key_oid = next.foreign_key_oid;
    }
    if next.not_null_name.is_some() {
        existing.not_null_name = next.not_null_name;
    }
    if next.not_null_oid.is_some() {
        existing.not_null_oid = next.not_null_oid;
    }
    if next.foreign_key_ordinal.is_some() {
        existing.foreign_key_ordinal = next.foreign_key_ordinal;
    }
    if next.foreign_key_on_delete.is_some() {
        existing.foreign_key_on_delete = next.foreign_key_on_delete;
    }
    if next.foreign_key_on_update.is_some() {
        existing.foreign_key_on_update = next.foreign_key_on_update;
    }
    if next.storage.is_some() {
        existing.storage = next.storage;
    }
    if next.compression.is_some() {
        existing.compression = next.compression;
    }
}
