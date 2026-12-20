use cassie_core::types::{CompositeField, CompositeRef, CompositeType};
use cassie_core::types::{DataType, DomainRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldMeta {
    pub name: String,
    /// The type SQL resolution sees; a domain column holds its base type here.
    pub data_type: DataType,
    /// The domain the column was declared with, if any (#828).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<DomainRef>,
    pub is_indexed: bool,
    pub boost: Option<f32>,
}

impl FieldMeta {
    /// A field declared as `data_type`, splitting a domain into its base type
    /// and its identity.
    #[must_use]
    pub fn declared(
        name: String,
        data_type: DataType,
        is_indexed: bool,
        boost: Option<f32>,
    ) -> Self {
        match data_type {
            DataType::Domain(domain) => Self {
                name,
                data_type: domain.base.flattened().clone(),
                domain: Some(domain),
                is_indexed,
                boost,
            },
            DataType::Composite(row)
                if row.fields.iter().any(|f| f.data_type.domain().is_some()) =>
            {
                Self {
                    name,
                    data_type: DataType::Composite(unconstrained(&row)),
                    domain: None,
                    is_indexed,
                    boost,
                }
            }
            other => Self {
                name,
                data_type: other,
                domain: None,
                is_indexed,
                boost,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionSchema {
    pub collection: String,
    pub fields: Vec<FieldMeta>,
}

impl CollectionSchema {
    pub fn new(collection: impl Into<String>) -> Self {
        Self {
            collection: collection.into(),
            fields: Vec::new(),
        }
    }

    #[must_use]
    pub fn from_type_schema(
        collection: impl Into<String>,
        schema: &cassie_core::types::Schema,
    ) -> Self {
        Self {
            collection: collection.into(),
            fields: schema
                .fields
                .iter()
                .map(|field| {
                    FieldMeta::declared(field.name.clone(), field.data_type.clone(), false, None)
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldMeta> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Whether this schema declares its own `id` column, which shadows the
    /// legacy `id` alias for the internal row identity (see
    /// [`cassie_core::types::row_identity`]).
    #[must_use]
    pub fn declares_id(&self) -> bool {
        cassie_core::types::row_identity::declares_id(
            self.fields.iter().map(|field| field.name.as_str()),
        )
    }
}
/// `descriptor` with every domain field flattened to its base type. A column
/// that embeds another table's row type stores this form, so the stale domain
/// snapshot never enforces; writes check the live domains instead.
#[must_use]
fn unconstrained(descriptor: &CompositeRef) -> CompositeRef {
    CompositeRef::new(CompositeType {
        fields: descriptor
            .fields
            .iter()
            .map(|field| CompositeField {
                name: field.name.clone(),
                data_type: field.data_type.flattened().clone(),
            })
            .collect(),
        ..(**descriptor).clone()
    })
}

/// The schema of a built-in virtual catalog view from its column declarations.
#[must_use]
pub fn virtual_view_schema(collection: &str, fields: Vec<(String, DataType)>) -> CollectionSchema {
    CollectionSchema {
        collection: collection.to_string(),
        fields: fields
            .into_iter()
            .map(|(name, data_type)| FieldMeta {
                name,
                data_type,
                domain: None,
                is_indexed: false,
                boost: None,
            })
            .collect(),
    }
}
