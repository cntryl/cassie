//! The names that PostgreSQL makes up for indexes and constraints.

use super::{derive_scoped_name, Catalog};
use cassie_runtime::CassieError;

const MAX_IDENTIFIER_BYTES: usize = 63;

/// `<table>_<columns>_<label>`. When that is too long, the longer of the first
/// two parts gives way.
#[must_use]
pub(crate) fn generated_object_name(table: &str, columns: &str, label: &str) -> String {
    let available = MAX_IDENTIFIER_BYTES.saturating_sub(label.len() + 2);
    let mut left = table.len();
    let mut right = columns.len();
    while left + right > available {
        if left > right {
            left -= 1;
        } else {
            right -= 1;
        }
    }
    if columns.is_empty() {
        return format!("{}_{label}", prefix(table, left));
    }
    format!("{}_{}_{label}", prefix(table, left), prefix(columns, right))
}

/// The scoped name `wanted` for a sequence that a column gets, or it with the
/// first number that no relation of its schema has.
pub(crate) fn free_sequence_name(
    catalog: &Catalog,
    wanted: &str,
    database: &str,
) -> Result<String, CassieError> {
    let mut name = wanted.to_owned();
    let mut number = 0_usize;
    while catalog.index_relation_name_occupied(&name, database, true, None)? {
        number += 1;
        name = derive_scoped_name(wanted, |local| format!("{local}{number}"));
    }
    Ok(name)
}

fn prefix(value: &str, bytes: usize) -> &str {
    let mut end = value.len().min(bytes);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
