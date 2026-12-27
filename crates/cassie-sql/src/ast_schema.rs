use serde::{Deserialize, Serialize};

use super::IdentifierPath;
use crate::declarations::FieldConstraint;
use cassie_core::types::DataType;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct AlterTableStatement<A = ()> {
    /// Written as `ALTER VIEW`, which takes only a view.
    #[serde(default)]
    pub view: bool,
    pub table: IdentifierPath,
    #[serde(default)]
    pub if_exists: bool,
    pub operation: AlterTableOperation<A>,
}

impl<A> AlterTableStatement<A> {
    #[must_use]
    pub const fn command_tag(&self) -> &'static str {
        if let AlterTableOperation::ConfirmOwner { target, .. } = &self.operation {
            return match target {
                OwnerTarget::Relation => "ALTER TABLE",
                OwnerTarget::View => "ALTER VIEW",
                OwnerTarget::Sequence => "ALTER SEQUENCE",
            };
        }
        if self.view {
            "ALTER VIEW"
        } else {
            "ALTER TABLE"
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum OwnerTarget {
    Relation,
    View,
    Sequence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum AlterTableOperation<A = ()> {
    Multiple {
        operations: Vec<AlterTableOperation<A>>,
    },
    AddColumn {
        field: String,
        data_type: DataType,
        #[serde(default)]
        if_not_exists: bool,
        #[serde(default)]
        constraints: Vec<FieldConstraint<A>>,
    },
    AddConstraint {
        constraints: Vec<FieldConstraint<A>>,
    },
    AddUniqueConstraintUsingIndex {
        constraint_name: Option<String>,
        index_name: String,
    },
    DropConstraint {
        name: String,
        if_exists: bool,
    },
    RenameConstraint {
        from: String,
        to: String,
    },
    /// Checks the rows that a `NOT VALID` constraint skipped.
    ValidateConstraint {
        name: String,
    },
    DropColumn {
        field: String,
        #[serde(default)]
        cascade: bool,
        #[serde(default)]
        if_exists: bool,
    },
    RenameColumn {
        from: String,
        to: String,
    },
    RenameTo {
        table: String,
    },
    ConfirmOwner {
        target: OwnerTarget,
        role: String,
    },
    SetSchema {
        schema: String,
    },
    SetAccessMethod {
        access_method: String,
    },
    /// `SET (...)` or `RESET (...)` of storage parameters that have no effect.
    IgnoredStorageParameters {
        names: Vec<String>,
    },
    AlterColumnSetDefault {
        field: String,
        default_value: Option<serde_json::Value>,
        default_expression: Option<String>,
        default_sequence: Option<String>,
    },
    AlterColumnDropDefault {
        field: String,
    },
    AlterColumnSetNotNull {
        field: String,
    },
    /// `ALTER COLUMN ... SET STORAGE` or `SET COMPRESSION` (catalog metadata only).
    AlterColumnStorage {
        field: String,
        setting: cassie_core::catalog::column_storage::ColumnStorageSetting,
    },
    AlterColumnDropNotNull {
        field: String,
    },
    /// `ADD GENERATED ... AS IDENTITY`, `SET GENERATED`/sequence options, or
    /// `DROP IDENTITY`.
    AlterColumnIdentity {
        field: String,
        action: IdentityAlteration,
    },
    AlterColumnType {
        field: String,
        data_type: DataType,
        using: super::Expr<A>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IdentityAlteration {
    Add {
        generation: cassie_core::catalog::declarations::IdentityGeneration,
        options: cassie_core::catalog::declarations::SequenceOptions,
    },
    Set {
        generation: Option<cassie_core::catalog::declarations::IdentityGeneration>,
        options: cassie_core::catalog::declarations::SequenceOptions,
    },
    Drop {
        if_exists: bool,
    },
    /// `DROP EXPRESSION`: a generated column becomes an ordinary one.
    DropExpression {
        if_exists: bool,
    },
}
