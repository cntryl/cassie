//! Names of the derived table that computes the window functions of a query
//! which uses them inside expressions (`parser::window_rows`).
//!
//! Its columns are those of each `*` of the query, with a marker after each,
//! and then the hidden columns that the expressions read.

use std::ops::Range;

/// The alias of the derived table.
pub const RELATION: &str = "__cassie_window_rows";
const STAR: &str = "__cassie_window_rows_";
const STAR_END: &str = "__cassie_star_end_";
const COLUMN: &str = "__cassie_column_";
const ORDER_NAME: &str = "__cassie_order_name_";

/// The hidden column `index`.
#[must_use]
pub(crate) fn column(index: usize) -> String {
    format!("{COLUMN}{index}")
}

/// The hidden column `index`, whose item is a name of `ORDER BY`.
#[must_use]
pub(crate) fn order_name(index: usize) -> String {
    format!("{ORDER_NAME}{index}")
}

/// Whether the column `alias` holds what a bare name in `ORDER BY` means: an
/// output column first, then a column of the source.
#[must_use]
pub fn is_order_name(alias: &str) -> bool {
    alias.starts_with(ORDER_NAME)
}

/// The item that reads the columns of the `*` at `index` out of the table.
#[must_use]
pub(crate) fn star(index: usize) -> String {
    format!("{STAR}{index}.*")
}

/// The marker after the columns of the `*` at `index`.
#[must_use]
pub(crate) fn star_end(index: usize) -> String {
    format!("{STAR_END}{index}")
}

/// Where the columns that the item `name` reads stand among all `columns` of
/// the table. `None` for any other `*`.
#[must_use]
pub fn star_range<'a>(
    name: &str,
    columns: impl IntoIterator<Item = &'a str>,
) -> Option<Range<usize>> {
    let index: usize = name.strip_prefix(STAR)?.strip_suffix(".*")?.parse().ok()?;
    let before = index.checked_sub(1).map(star_end);
    let after = star_end(index);
    let mut start = 0;
    for (at, column) in columns.into_iter().enumerate() {
        if before.as_deref() == Some(column) {
            start = at + 1;
        } else if column == after {
            return Some(start..at);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{star, star_range};

    #[test]
    fn should_find_the_columns_of_each_star() {
        // Arrange
        let columns = [
            "id",
            "n",
            "__cassie_star_end_0",
            "id",
            "__cassie_star_end_1",
            "__cassie_column_0",
        ];

        // Act
        let found = [star(0), star(1), star(2), "t.*".to_owned()]
            .map(|name| star_range(&name, columns.iter().copied()));

        // Assert
        assert_eq!(found, [Some(0..2), Some(3..4), None, None]);
    }
}
