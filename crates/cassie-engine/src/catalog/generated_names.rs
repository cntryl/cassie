//! The names that PostgreSQL makes up for indexes and constraints.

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
    format!("{}_{}_{label}", prefix(table, left), prefix(columns, right))
}

fn prefix(value: &str, bytes: usize) -> &str {
    let mut end = value.len().min(bytes);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
