//! SQL-bearing routine, view, and extension catalog records.

use serde::{Deserialize, Serialize};

use cassie_core::types::DataType;
use cassie_core::types::Schema;

/// One registered finite built-in extension profile in a database.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionMeta {
    pub format_version: u16,
    pub database: String,
    pub name: String,
    pub version: String,
    pub schema: String,
    pub owner_oid: u32,
    pub object_id: u64,
    pub digest_text_object_id: Option<u64>,
    pub digest_bytea_object_id: Option<u64>,
    pub vector_type_object_id: Option<u64>,
    pub vector_catalog_identities: Option<VectorCatalogIdentitySet>,
}

/// PostgreSQL catalog object IDs owned by the selected pgvector profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VectorCatalogIdentitySet {
    pub operators: VectorDistanceOperatorIds,
    pub hnsw: VectorAnnCatalogIdentityIds,
    pub ivfflat: VectorAnnCatalogIdentityIds,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VectorDistanceOperatorIds {
    pub l2: u64,
    pub inner_product: u64,
    pub cosine: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VectorAnnCatalogIdentityIds {
    pub access_method: u64,
    pub l2_operator_family: u64,
    pub inner_product_operator_family: u64,
    pub cosine_operator_family: u64,
    pub l2_operator_class: u64,
    pub inner_product_operator_class: u64,
    pub cosine_operator_class: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Volatility {
    Immutable,
    Stable,
    Volatile,
}

impl From<crate::ast::Volatility> for Volatility {
    fn from(value: crate::ast::Volatility) -> Self {
        match value {
            crate::ast::Volatility::Immutable => Self::Immutable,
            crate::ast::Volatility::Stable => Self::Stable,
            crate::ast::Volatility::Volatile => Self::Volatile,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionArgMeta {
    pub name: String,
    pub data_type: DataType,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionMeta {
    /// How the body reads: zero or `DECLARED_COLUMN_LISTS_VERSION`.
    #[serde(default, skip_serializing_if = "crate::definition_guard::is_legacy")]
    pub definition_semantics_version: u32,
    pub name: String,
    pub args: Vec<FunctionArgMeta>,
    pub return_type: DataType,
    pub volatility: Volatility,
    pub body: String,
    /// Stable routine identity allocated at creation and kept by replacement;
    /// zero marks a row stored before identities existed and publishes no OID.
    #[serde(default)]
    pub object_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcedureMeta {
    /// How the body reads: zero or `DECLARED_COLUMN_LISTS_VERSION`.
    #[serde(default, skip_serializing_if = "crate::definition_guard::is_legacy")]
    pub definition_semantics_version: u32,
    pub name: String,
    pub args: Vec<FunctionArgMeta>,
    pub body: String,
    /// Stable routine identity; see [`FunctionMeta::object_id`].
    #[serde(default)]
    pub object_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewMeta {
    /// Durable expression contract: zero is legacy; one admits selected null-safe predicates.
    #[serde(default, skip_serializing_if = "crate::definition_guard::is_legacy")]
    pub definition_semantics_version: u32,
    pub name: String,
    pub query: String,
    pub schema: Schema,
    /// Stable relation identity allocated at creation; renames keep it.
    #[serde(default)]
    pub object_id: u64,
    /// Selected extension identities required by this query, including dependencies
    /// inherited from referenced stored views.
    pub extension_dependency_ids: Vec<u64>,
    /// Stable user-function identities resolved when the view was created.
    #[serde(default)]
    pub function_dependency_ids: Vec<u64>,
    /// Database and search path used to resolve unqualified function calls.
    #[serde(default)]
    pub function_dependency_database: String,
    #[serde(default)]
    pub function_dependency_search_path: Vec<String>,
    /// The relations that the query read at creation. An unqualified name in it
    /// means one of them, also when a newer relation of that name comes first
    /// on the path. Empty in records of an earlier version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub definition_relations: Vec<String>,
}

impl ViewMeta {
    pub fn new(name: impl Into<String>, query: impl Into<String>, schema: Schema) -> Self {
        Self {
            definition_semantics_version: 0,
            name: name.into(),
            query: query.into(),
            schema,
            object_id: 0,
            extension_dependency_ids: Vec::new(),
            function_dependency_ids: Vec::new(),
            function_dependency_database: String::new(),
            function_dependency_search_path: Vec::new(),
            definition_relations: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ViewMeta;
    use cassie_core::types::Schema;

    #[test]
    fn should_preserve_view_definition_encoding_across_versions() {
        // Arrange
        let mut view = ViewMeta::new(
            "public.active",
            "SELECT id FROM events",
            Schema { fields: vec![] },
        );

        // Act
        let legacy = serde_json::to_value(&view).expect("serialize legacy view");
        view.definition_semantics_version = 1;
        let versioned = serde_json::to_value(&view).expect("serialize versioned view");

        // Assert
        assert!(legacy.get("definition_semantics_version").is_none());
        assert_eq!(versioned["definition_semantics_version"], 1);
        assert_eq!(versioned["query"], "SELECT id FROM events");
    }
}
