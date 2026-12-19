use cassie_core::types::DataType;

use crate::virtual_views::row::{bool_value, int_value, string};
use crate::virtual_views::VirtualRow;

pub const DEFAULT_COLLATION_OID: i64 = 100;
const C_COLLATION_OID: i64 = 950;

#[must_use]
pub fn schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        text("collname"),
        text("collprovider"),
        boolean("collisdeterministic"),
    ]
}

#[must_use]
pub fn rows() -> Vec<VirtualRow> {
    [
        ("default", DEFAULT_COLLATION_OID, "d"),
        ("C", C_COLLATION_OID, "c"),
        ("POSIX", 951, "c"),
    ]
    .into_iter()
    .map(|(name, oid, provider)| {
        vec![
            int_value("oid", oid),
            string("collname", name),
            string("collprovider", provider),
            bool_value("collisdeterministic", true),
        ]
    })
    .collect()
}

#[must_use]
pub fn type_oid(data_type: &DataType) -> i64 {
    match data_type {
        DataType::Text | DataType::Char { .. } | DataType::Varchar { .. } => DEFAULT_COLLATION_OID,
        DataType::Name => C_COLLATION_OID,
        DataType::Array(element) => type_oid(element),
        _ => 0,
    }
}

fn oid(name: &str) -> (String, DataType) {
    (
        name.to_owned(),
        DataType::ObjectId(cassie_core::types::ObjectIdKind::Oid),
    )
}

fn text(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Text)
}

fn boolean(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Boolean)
}
