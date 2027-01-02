//! Stable query/cache identity records and parameter shaping.

use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::io::{self, Write};
use std::sync::LazyLock;

use cassie_core::types::{typed::TypedValue, Value};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionMode {
    SimpleQuery,
    DescribeQuery,
    ExtendedQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlanCacheKey {
    pub sql_fingerprint: u64,
    pub schema_epoch: u64,
    pub index_feedback_epoch: u64,
    pub cost_model_version: u32,
    #[serde(default)]
    pub adaptive_config_hash: u64,
    pub parameter_shape: Vec<ParameterShape>,
    pub mode: ExecutionMode,
    pub database: Option<String>,
    #[serde(default)]
    pub search_path: Vec<String>,
    /// Target authority of a shared prepared-DML plan; `None` for other plans.
    #[serde(default)]
    pub dml: Option<DmlPlanIdentity>,
}

/// The resolved target relation a prepared-DML plan was compiled against.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DmlPlanIdentity {
    pub target: String,
    pub target_identity: u64,
    pub target_revision: u64,
    pub catalog_epoch: u64,
    pub parameter_oids: Vec<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParameterShape {
    Null,
    Bool,
    Int64,
    Float64,
    String,
    Vector(usize),
    Array,
    Json,
}

/// Which committed rows a result was computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResultVersion {
    /// Every row in the database, at this data epoch.
    Database(u64),
    /// The rows of the tables the statement reads, last changed at this
    /// storage publication. The statement determines its tables.
    Tables(u64),
}

impl ResultVersion {
    /// Whether `self` is known to describe older rows than `other`.
    #[must_use]
    pub const fn is_older_than(self, other: Self) -> bool {
        match (self, other) {
            (Self::Database(old), Self::Database(new)) | (Self::Tables(old), Self::Tables(new)) => {
                old < new
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExecutionResultCacheKey {
    pub sql_fingerprint: u64,
    pub params_hash: u64,
    pub schema_epoch: u64,
    pub version: ResultVersion,
    pub user: String,
    pub database: Option<String>,
    /// The path as written. What it finds also depends on `user` and
    /// `temporary_schema`.
    pub search_path: Vec<String>,
    /// The schema of the session's temporary tables, once it has held one.
    pub temporary_schema: Option<String>,
    pub settings_fingerprint: u64,
    pub mode: ExecutionMode,
    /// Wire results carry `PostgreSQL` row descriptions, not embedded ones.
    pub wire_output: bool,
}

impl ExecutionResultCacheKey {
    /// Whether both keys name one statement in one context, at any version of
    /// the schema or rows it reads.
    #[must_use]
    pub fn same_statement(&self, other: &Self) -> bool {
        self.sql_fingerprint == other.sql_fingerprint
            && self.params_hash == other.params_hash
            && self.settings_fingerprint == other.settings_fingerprint
            && self.mode == other.mode
            && self.wire_output == other.wire_output
            && self.user == other.user
            && self.database == other.database
            && self.search_path == other.search_path
            && self.temporary_schema == other.temporary_schema
    }
}

/// Hashes parameter values without materializing JSON serialization buffers.
///
/// Every value is hashed as it is written, not as it compares: `1 month` and
/// `30 days`, or `1.0` and `1.00`, are equal but give different answers.
///
/// # Panics
/// Panics if a JSON value or record type cannot serialize into the infallible
/// hashing sink.
#[must_use]
pub fn hash_params(params: &[Value]) -> u64 {
    let mut hasher = parameter_hasher();
    for param in params {
        hash_value(&mut hasher, param);
    }
    hasher.finish()
}

/// A hasher keyed anew for each process. A cache hit does not compare the
/// values, so a client must not be able to compute two parameter lists with one
/// hash. The hash is never stored.
fn parameter_hasher() -> DefaultHasher {
    static SEED: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    SEED.build_hasher()
}

fn hash_value(hasher: &mut DefaultHasher, value: &Value) {
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(value) => {
            1u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Int64(value) => {
            2u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Float64(value) => {
            3u8.hash(hasher);
            value.to_bits().hash(hasher);
        }
        Value::String(value) => {
            4u8.hash(hasher);
            value.hash(hasher);
        }
        Value::Vector(vector) => {
            5u8.hash(hasher);
            vector.values.len().hash(hasher);
            for value in &vector.values {
                value.to_bits().hash(hasher);
            }
        }
        Value::Array(array) => {
            8u8.hash(hasher);
            array.dimensions().len().hash(hasher);
            for dimension in array.dimensions() {
                dimension.length.hash(hasher);
                dimension.lower_bound.hash(hasher);
            }
            for value in array.elements() {
                hash_value(hasher, value);
            }
        }
        Value::Json(value) => {
            6u8.hash(hasher);
            hash_serialized(hasher, value);
        }
        Value::Typed(value) => {
            7u8.hash(hasher);
            hash_typed(hasher, value);
        }
    }
}

/// Never hash [`TypedValue::key`] here: it is the comparison key, which is the
/// same for values that are only equal.
fn hash_typed(hasher: &mut DefaultHasher, value: &TypedValue) {
    std::mem::discriminant(value).hash(hasher);
    match value {
        TypedValue::Real(value) => value.to_bits().hash(hasher),
        TypedValue::Numeric(value) => value.hash(hasher),
        TypedValue::Inet(value) | TypedValue::Cidr(value) => value.hash(hasher),
        TypedValue::Macaddr(value) => value.hash(hasher),
        TypedValue::Macaddr8(value) => value.hash(hasher),
        TypedValue::PgLsn(value) => value.hash(hasher),
        TypedValue::Bit(value) | TypedValue::VarBit(value) => value.hash(hasher),
        TypedValue::Date(value) => value.hash(hasher),
        TypedValue::Time(value) | TypedValue::Timestamp(value) | TypedValue::TimestampTz(value) => {
            value.hash(hasher);
        }
        TypedValue::TimeTz(value) => value.hash(hasher),
        TypedValue::Interval(value) => value.hash(hasher),
        TypedValue::Record(value) => {
            hash_serialized(hasher, &**value.descriptor());
            for field in value.fields() {
                hash_value(hasher, field);
            }
        }
        TypedValue::Enum(value) => {
            value.descriptor().oid.hash(hasher);
            value.descriptor().revision.hash(hasher);
            value.member_id().hash(hasher);
        }
    }
}

fn hash_serialized(hasher: &mut DefaultHasher, value: &impl Serialize) {
    serde_json::to_writer(JsonHashWriter(hasher), value)
        .expect("parameter values serialize into the parameter hasher");
    hasher.write_u8(0xff);
}

/// Converts values to the parameter families used by the plan cache.
#[must_use]
pub fn parameter_shape(params: &[Value]) -> Vec<ParameterShape> {
    params.iter().map(parameter_shape_for_value).collect()
}

fn parameter_shape_for_value(value: &Value) -> ParameterShape {
    match value {
        Value::Null => ParameterShape::Null,
        Value::Bool(_) => ParameterShape::Bool,
        Value::Int64(_) => ParameterShape::Int64,
        Value::Float64(_) => ParameterShape::Float64,
        Value::String(_) | Value::Typed(_) => ParameterShape::String,
        Value::Vector(vector) => ParameterShape::Vector(vector.values.len()),
        Value::Json(_) => ParameterShape::Json,
        Value::Array(_) => ParameterShape::Array,
    }
}

struct JsonHashWriter<'a>(&'a mut DefaultHasher);

impl Write for JsonHashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "identity_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "identity_typed_tests.rs"]
mod typed_tests;
