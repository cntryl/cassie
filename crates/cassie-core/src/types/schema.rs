use serde::{Deserialize, Serialize};

use super::builtin::{type_metadata, TypeMetadata};

/// Context-free vector OID resolution is deliberately disabled.
///
/// Vector type identity belongs to the active database catalog, and dimensions
/// are carried by typmod or the value frame. Protocol/catalog callers must use
/// that context instead of inferring identity from an OID range.
#[must_use]
pub fn vector_dimensions_for_oid(_type_oid: i64) -> Option<usize> {
    None
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DataType {
    Null,
    SmallInt,
    Int,
    BigInt,
    Float,
    Boolean,
    Name,
    Text,
    Char {
        length: Option<u32>,
    },
    Varchar {
        length: Option<u32>,
    },
    Uuid,
    Bytea,
    Date,
    Time,
    Timestamp,
    Vector(Option<usize>),
    Json,
    Jsonb,
    JsonPath,
    Array(Box<DataType>),
    /// A named composite type or the transient `record` of a `ROW(...)` value.
    Composite(super::CompositeRef),
    /// A named domain (#828); SQL resolution flattens it to its base type.
    Domain(super::DomainRef),
    /// A named enum type (#827); values are stored by immutable member id.
    Enum(super::EnumRef),
    ObjectId(super::ObjectIdKind),
    Extended(super::extended::ExtendedType),
}

impl DataType {
    #[must_use]
    pub const fn is_json(&self) -> bool {
        matches!(self, Self::Json | Self::Jsonb)
    }

    /// Whether a value of a row does not tell this type, so that the row has to
    /// carry it: the text of a `json` or `char` value is a plain string.
    #[must_use]
    pub const fn travels_with_rows(&self) -> bool {
        matches!(
            self,
            Self::Array(_) | Self::Json | Self::Jsonb | Self::Char { .. }
        )
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn parse_sql(raw: &str) -> Result<Self, String> {
        parse_sql_type(raw)
    }

    #[must_use]
    pub fn type_name(&self) -> String {
        match self {
            Self::Null => "null".to_string(),
            Self::SmallInt => "smallint".to_string(),
            Self::Int => "int".to_string(),
            Self::BigInt => "bigint".to_string(),
            Self::Float => "float".to_string(),
            Self::Boolean => "boolean".to_string(),
            Self::Name => "name".to_string(),
            Self::Text => "text".to_string(),
            Self::Char { length } => match length {
                Some(length) => format!("char({length})"),
                None => "bpchar".to_string(),
            },
            Self::Varchar { length } => match length {
                Some(length) => format!("varchar({length})"),
                None => "varchar".to_string(),
            },
            Self::Uuid => "uuid".to_string(),
            Self::Bytea => "bytea".to_string(),
            Self::Date => "date".to_string(),
            Self::Time => "time".to_string(),
            Self::Timestamp => "timestamp".to_string(),
            Self::Vector(Some(dimensions)) => format!("vector({dimensions})"),
            Self::Vector(None) => "vector".to_string(),
            Self::Json => "json".to_string(),
            Self::Jsonb => "jsonb".to_string(),
            Self::JsonPath => "jsonpath".to_string(),
            Self::Array(inner) => format!("{}[]", inner.type_name()),
            Self::Composite(descriptor) => descriptor.name.clone(),
            Self::Domain(descriptor) => descriptor.name.clone(),
            Self::Enum(descriptor) => descriptor.name.clone(),
            Self::ObjectId(kind) => kind.name().to_string(),
            Self::Extended(kind) => kind.type_name(),
        }
    }

    #[must_use]
    pub fn type_oid(&self) -> i64 {
        const OID_ARRAY_BASE: i64 = 34000;
        match type_metadata(self) {
            TypeMetadata::Scalar(metadata) => i64::from(metadata.oid),
            TypeMetadata::Vector => 0,
            TypeMetadata::Composite(descriptor) => i64::from(descriptor.oid),
            TypeMetadata::Enum(descriptor) => i64::from(descriptor.oid),
            TypeMetadata::Array(inner) => {
                let element = match inner {
                    Self::Vector(_) => return 0,
                    // A composite array's OID is allocated with its element type.
                    Self::Composite(descriptor) => return i64::from(descriptor.array_oid),
                    Self::Enum(descriptor) => return i64::from(descriptor.array_oid),
                    other => other.type_oid(),
                };
                u32::try_from(element)
                    .ok()
                    .and_then(super::builtin::builtin_array_oid)
                    .map_or_else(|| OID_ARRAY_BASE + element % 10000, i64::from)
            }
        }
    }

    #[must_use]
    pub fn typlen(&self) -> i16 {
        match type_metadata(self) {
            TypeMetadata::Scalar(metadata) => metadata.typlen,
            TypeMetadata::Enum(_) => 4,
            TypeMetadata::Vector | TypeMetadata::Array(_) | TypeMetadata::Composite(_) => -1,
        }
    }

    #[must_use]
    pub fn atttypmod(&self) -> i32 {
        match self {
            Self::Varchar { length } => {
                let length = *length;
                length
                    .and_then(|length| i32::try_from(length).ok())
                    .and_then(|length| length.checked_add(4))
                    .unwrap_or(-1)
            }
            Self::Char { length } => length
                .and_then(|length| length.checked_add(4))
                .and_then(|length| i32::try_from(length).ok())
                .unwrap_or(-1),
            Self::Vector(Some(dimensions)) => i32::try_from(*dimensions).unwrap_or(-1),
            Self::Extended(kind) => kind.typmod(),
            Self::Array(element) => element.atttypmod(),
            Self::Domain(descriptor) => descriptor.base.atttypmod(),
            _ => -1,
        }
    }
}

impl DataType {
    /// The type SQL resolution sees: a domain is its base type, anything else
    /// is itself.
    #[must_use]
    pub fn flattened(&self) -> &Self {
        match self {
            Self::Domain(descriptor) => descriptor.base.flattened(),
            other => other,
        }
    }

    /// The domain this declared type names, if any.
    #[must_use]
    pub const fn domain(&self) -> Option<&super::DomainRef> {
        match self {
            Self::Domain(descriptor) => Some(descriptor),
            _ => None,
        }
    }
}

fn parse_sql_type(raw: &str) -> Result<DataType, String> {
    let raw = raw.trim();
    if raw.ends_with("[]") {
        let inner = parse_sql_type(raw.strip_suffix("[]").unwrap_or(raw).trim())?;
        if matches!(inner, DataType::JsonPath) {
            return Err("JSONPATH arrays are not supported".to_string());
        }
        if matches!(inner, DataType::Array(_)) {
            return Err("array-of-array types are not supported".to_string());
        }
        return Ok(DataType::Array(Box::new(inner)));
    }

    let lower = raw.to_lowercase();
    if let Some(temporal) = super::extended::temporal_type_name(&lower) {
        return temporal;
    }
    if let Some(local_name) = lower.strip_prefix("pg_catalog.") {
        return parse_pg_catalog_type(raw, local_name);
    }
    if lower.split_whitespace().eq(["double", "precision"]) {
        return Ok(DataType::Float);
    }
    let (base, modifier) = lower
        .split_once('(')
        .map_or((lower.as_str(), ""), |(base, _)| {
            (base, &lower[base.len()..])
        });
    if base.trim() == "vector" && modifier.is_empty() {
        return Ok(DataType::Vector(None));
    }
    if base.trim() == "float" && !modifier.is_empty() {
        return parse_float_type(modifier, raw);
    }
    let canonical = if base.split_whitespace().eq(["character"])
        || base.split_whitespace().eq(["national", "character"])
        || base.split_whitespace().eq(["nchar"])
        || (base.split_whitespace().eq(["bpchar"]) && !modifier.is_empty())
    {
        Some("char")
    } else if base.split_whitespace().eq(["character", "varying"])
        || base.split_whitespace().eq(["char", "varying"])
        || base
            .split_whitespace()
            .eq(["national", "character", "varying"])
        || base.split_whitespace().eq(["nchar", "varying"])
    {
        Some("varchar")
    } else {
        None
    };
    if let Some(canonical) = canonical {
        return parse_sql_type(&format!("{canonical}{modifier}"));
    }
    if let Some(bit) = super::extended::bit_string::parse_type_name(base, modifier) {
        return bit.map(DataType::Extended);
    }
    if let Some(temporal) = lower.strip_suffix(" without time zone") {
        if temporal.starts_with("timestamp") || temporal.starts_with("time") {
            return parse_sql_type(temporal);
        }
    }
    if let Some(inner) = lower.strip_prefix("vector(") {
        let Some(inner) = inner.strip_suffix(')') else {
            return Err(format!("invalid vector type '{raw}'"));
        };
        let dimensions = inner
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid VECTOR dimension '{raw}'"))?;
        if !(1..=16_000).contains(&dimensions) {
            return Err(format!(
                "VECTOR dimension must be between 1 and 16000 in '{raw}'"
            ));
        }
        return Ok(DataType::Vector(Some(dimensions)));
    }

    if let Some(length) = parse_string_type_with_length(&lower, "char") {
        return length;
    }

    if let Some(length) = parse_string_type_with_length(&lower, "varchar") {
        return length;
    }

    if parse_type_with_ignored_precision(&lower, "timestamp")? {
        return Ok(DataType::Timestamp);
    }

    if parse_type_with_ignored_precision(&lower, "time")? {
        return Ok(DataType::Time);
    }

    if let Some(numeric) = super::extended::numeric::parse_type_name(&lower) {
        return numeric
            .map(|typmod| DataType::Extended(super::extended::ExtendedType::Numeric(typmod)));
    }

    named_type(&lower, raw)
}

fn parse_pg_catalog_type(raw: &str, local_name: &str) -> Result<DataType, String> {
    let data_type = parse_sql_type(local_name).map_err(|message| {
        if message.starts_with("unsupported data type '") {
            format!("unsupported data type '{raw}'")
        } else {
            message
        }
    })?;
    let is_selected_builtin = u32::try_from(data_type.type_oid())
        .ok()
        .and_then(super::builtin::builtin_for_oid)
        .is_some_and(|metadata| metadata.kind != super::builtin::BuiltinKind::Unknown);
    if !is_selected_builtin {
        return Err(format!("unsupported data type '{raw}'"));
    }
    Ok(data_type)
}

fn parse_float_type(modifier: &str, raw: &str) -> Result<DataType, String> {
    let precision = parse_float_precision(modifier, raw)?;
    Ok(if precision <= 24 {
        DataType::Extended(super::extended::ExtendedType::Real)
    } else {
        DataType::Float
    })
}

fn parse_float_precision(modifier: &str, raw: &str) -> Result<u32, String> {
    let Some(precision) = modifier
        .strip_prefix('(')
        .and_then(|modifier| modifier.strip_suffix(')'))
    else {
        return Err(format!("unsupported modifier in '{raw}'"));
    };
    let precision = precision.trim();
    if precision.is_empty() || !precision.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid FLOAT precision '{raw}'"));
    }
    let precision = precision
        .parse::<u32>()
        .map_err(|_| format!("invalid FLOAT precision '{raw}'"))?;
    if precision == 0 {
        return Err("FLOAT precision must be at least 1 bit".to_string());
    }
    if precision > 53 {
        return Err("FLOAT precision must be less than 54 bits".to_string());
    }
    Ok(precision)
}

/// A type named by a single keyword or alias.
fn named_type(lower: &str, raw: &str) -> Result<DataType, String> {
    match lower {
        "null" => Ok(DataType::Null),
        "smallint" | "int2" => Ok(DataType::SmallInt),
        "int" | "integer" | "int4" => Ok(DataType::Int),
        "bigint" | "int8" => Ok(DataType::BigInt),
        "float" | "float8" | "double" => Ok(DataType::Float),
        "boolean" | "bool" => Ok(DataType::Boolean),
        "name" => Ok(DataType::Name),
        "text" | "string" => Ok(DataType::Text),
        "bpchar" => Ok(DataType::Char { length: None }),
        "uuid" => Ok(DataType::Uuid),
        "bytea" => Ok(DataType::Bytea),
        "date" => Ok(DataType::Date),
        "time" => Ok(DataType::Time),
        "timestamp" => Ok(DataType::Timestamp),
        "json" => Ok(DataType::Json),
        "jsonb" => Ok(DataType::Jsonb),
        "jsonpath" => Ok(DataType::JsonPath),
        name => super::ObjectIdKind::from_name(name)
            .map(DataType::ObjectId)
            .or_else(|| super::extended::ExtendedType::from_sql_name(name).map(DataType::Extended))
            .ok_or_else(|| format!("unsupported data type '{raw}'")),
    }
}

fn parse_type_with_ignored_precision(raw: &str, kind: &str) -> Result<bool, String> {
    let Some(rest) = raw.strip_prefix(&format!("{kind}(")) else {
        return Ok(false);
    };
    let Some(rest) = rest.strip_suffix(')') else {
        return Err(format!("unsupported modifier in '{raw}'"));
    };
    let precision = rest
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid {kind} precision '{raw}'"))?;
    if precision > 6 {
        return Err(format!("{kind} precision cannot exceed 6"));
    }
    Ok(true)
}

fn parse_string_type_with_length(raw: &str, kind: &str) -> Option<Result<DataType, String>> {
    if raw == kind {
        return if kind == "char" {
            Some(Ok(DataType::Char { length: Some(1) }))
        } else {
            Some(Ok(DataType::Varchar { length: None }))
        };
    }

    let rest = raw.strip_prefix(&format!("{kind}("))?;
    let Some(rest) = rest.strip_suffix(')') else {
        return Some(Err(format!("unsupported modifier in '{raw}'")));
    };

    let Ok(length) = rest.trim().parse::<u32>() else {
        return Some(Err(format!("invalid {kind} length '{raw}'")));
    };
    if length == 0 {
        return Some(Err(format!("{kind} length cannot be zero")));
    }

    if kind == "char" {
        Some(Ok(DataType::Char {
            length: Some(length),
        }))
    } else {
        Some(Ok(DataType::Varchar {
            length: Some(length),
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldSchema {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schema {
    pub fields: Vec<FieldSchema>,
}

impl Schema {
    #[must_use]
    pub fn vector_fields(&self) -> Vec<&FieldSchema> {
        self.fields
            .iter()
            .filter(|f| matches!(f.data_type, DataType::Vector(_)))
            .collect()
    }
}

impl std::iter::FromIterator<(String, DataType)> for Schema {
    fn from_iter<T: IntoIterator<Item = (String, DataType)>>(iter: T) -> Self {
        Self {
            fields: iter
                .into_iter()
                .map(|(name, data_type)| FieldSchema {
                    name,
                    data_type,
                    nullable: true,
                })
                .collect(),
        }
    }
}

impl Schema {
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldSchema> {
        self.fields.iter().find(|f| f.name == name)
    }
}
