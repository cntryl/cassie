//! `TRUNCATE` table-set expansion: listed tables plus `CASCADE` dependents.

/// A listed table is referenced by a foreign key from a table that was not
/// included, and `CASCADE` was not requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlistedReference {
    /// The referencing table that must be truncated at the same time.
    pub referencing: String,
    /// The referenced table named by the statement or by a cascade step.
    pub referenced: String,
}

/// Expand the listed tables to the full truncation set.
///
/// Names are de-duplicated case-insensitively in first-seen order. Each table
/// is canonicalized with `canonical` before it is recorded. Under `cascade`,
/// every table returned by `referencing` for a member is appended; otherwise
/// the first such table is reported as an [`UnlistedReference`].
///
/// # Errors
/// Returns [`UnlistedReference`] when a referencing table is not listed and
/// `cascade` is false.
pub fn expand_truncated_tables(
    listed: &[String],
    cascade: bool,
    mut canonical: impl FnMut(&str) -> String,
    mut referencing: impl FnMut(&str) -> Vec<String>,
) -> Result<Vec<String>, UnlistedReference> {
    let mut tables = Vec::<String>::new();
    for table in listed {
        let name = canonical(table);
        if !tables
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&name))
        {
            tables.push(name);
        }
    }
    let mut index = 0;
    while index < tables.len() {
        let referenced = tables[index].clone();
        for referencing_table in referencing(&referenced) {
            if tables
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&referencing_table))
            {
                continue;
            }
            if !cascade {
                return Err(UnlistedReference {
                    referencing: referencing_table,
                    referenced,
                });
            }
            tables.push(referencing_table);
        }
        index += 1;
    }
    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(name: &str) -> String {
        name.to_string()
    }

    #[test]
    fn should_deduplicate_listed_tables_case_insensitively() {
        // Arrange
        let listed = vec!["Orders".to_string(), "orders".to_string()];

        // Act
        let tables = expand_truncated_tables(&listed, false, identity, |_| Vec::new());

        // Assert
        assert_eq!(tables, Ok(vec!["Orders".to_string()]));
    }

    #[test]
    fn should_append_referencing_tables_under_cascade() {
        // Arrange
        let listed = vec!["customers".to_string()];
        let referencing = |table: &str| {
            if table == "customers" {
                vec!["orders".to_string()]
            } else {
                Vec::new()
            }
        };

        // Act
        let tables = expand_truncated_tables(&listed, true, identity, referencing);

        // Assert
        assert_eq!(
            tables,
            Ok(vec!["customers".to_string(), "orders".to_string()])
        );
    }

    #[test]
    fn should_report_unlisted_reference_without_cascade() {
        // Arrange
        let listed = vec!["customers".to_string()];
        let referencing = |table: &str| {
            if table == "customers" {
                vec!["orders".to_string()]
            } else {
                Vec::new()
            }
        };

        // Act
        let result = expand_truncated_tables(&listed, false, identity, referencing);

        // Assert
        assert_eq!(
            result,
            Err(UnlistedReference {
                referencing: "orders".to_string(),
                referenced: "customers".to_string(),
            })
        );
    }
}
