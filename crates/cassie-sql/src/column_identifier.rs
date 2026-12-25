use crate::sql::ast::IdentifierComponent;
use cassie_core::catalog::scope::canonical_identifier_component;

/// A column reference keeps delimiter state for its final component while
/// retaining the engine's existing case-insensitive relation qualifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct ColumnIdentifierPath {
    components: Vec<IdentifierComponent>,
}

impl ColumnIdentifierPath {
    #[doc(hidden)]
    #[must_use]
    pub fn is_qualified_wildcard(raw: &str) -> bool {
        raw.ends_with(".*")
            && Self::parse(raw).is_ok_and(|path| path.is_qualified() && path.final_name() == "*")
    }

    /// Retains quoted qualifier identity for an alias namespace. Catalog
    /// qualifier lookup keeps using its historical folded key.
    #[doc(hidden)]
    #[must_use]
    pub fn namespace_key(&self) -> String {
        let last = self.components.len() - 1;
        self.components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                if index == last {
                    self.field_lookup_key()
                } else if component.is_delimited()
                    && (component.value() != component.value().to_ascii_lowercase()
                        || component.value().contains(['.', '"'])
                        || component.value().chars().any(char::is_whitespace))
                {
                    format!("\"{}\"", component.value().replace('"', "\"\""))
                } else {
                    component.value().to_ascii_lowercase()
                }
            })
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Returns relation-qualifier variants in their delimiter-sensitive
    /// spelling. A quoted upper-case component remains distinct from the
    /// unquoted lower-case component.
    #[doc(hidden)]
    #[must_use]
    pub fn exact_namespace_keys(&self) -> Vec<String> {
        let final_index = self.components.len().saturating_sub(1);
        (0..final_index)
            .map(|start| {
                self.components[start..final_index]
                    .iter()
                    .map(|component| {
                        let value = if component.is_delimited() {
                            component.value().to_string()
                        } else {
                            component.value().to_ascii_lowercase()
                        };
                        canonical_identifier_component(&value)
                    })
                    .collect::<Vec<_>>()
                    .join(".")
            })
            .collect()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn namespace_qualifier(&self) -> Option<String> {
        (self.components.len() == 2).then(|| {
            let component = &self.components[0];
            if component.is_delimited() {
                component.value().to_string()
            } else {
                component.value().to_ascii_lowercase()
            }
        })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn namespace_prefix_keys(&self) -> Vec<String> {
        let final_index = self.components.len() - 1;
        (0..final_index)
            .map(|start| {
                Self {
                    components: self.components[start..final_index].to_vec(),
                }
                .lookup_key()
            })
            .collect()
    }
    /// Returns the canonical key for a SQL column reference's final component.
    #[doc(hidden)]
    #[must_use]
    pub fn reference_field_key(raw: &str) -> String {
        Self::parse(raw).map_or_else(|_| raw.to_ascii_lowercase(), |path| path.field_lookup_key())
    }

    /// Returns the canonical key for a catalog field's stored spelling.
    #[doc(hidden)]
    #[must_use]
    pub fn stored_field_key(raw: &str) -> String {
        canonical_identifier_component(raw)
    }

    /// Returns a row entry key with relation qualifiers folded and the final
    /// stored field spelling retained exactly.
    #[doc(hidden)]
    #[must_use]
    pub fn stored_row_lookup_key(raw: &str) -> String {
        let mut path = Self::parse(raw).unwrap_or_else(|_| Self::from_field_name(raw));
        let final_index = path.components.len() - 1;
        let final_name = path.components[final_index].value().to_string();
        path.components[final_index] = IdentifierComponent::delimited(final_name);
        path.lookup_key()
    }

    /// Returns the exact stored spelling of a row entry's final field.
    #[doc(hidden)]
    #[must_use]
    pub fn stored_row_field_key(raw: &str) -> String {
        let path = Self::parse(raw).unwrap_or_else(|_| Self::from_field_name(raw));
        Self::stored_field_key(path.final_name())
    }

    /// Matches either a literal catalog field name or an encoded SQL column
    /// reference to a stored catalog field name.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_stored_field(reference: &str, stored_name: &str) -> bool {
        reference == stored_name || Self::reference_matches_stored(reference, stored_name)
    }

    /// Whether two stored field spellings have the same key. A stored key is
    /// the spelling itself or that spelling quoted, and a bare key never
    /// contains a quote, so equal keys come only from equal spellings.
    #[doc(hidden)]
    #[must_use]
    pub fn same_stored_field(left: &str, right: &str) -> bool {
        left == right
    }

    /// Whether `reference_field_key(reference)` equals
    /// `stored_field_key(stored_name)`. A reference with no quote, dot or
    /// whitespace is one unquoted component whose key is its ASCII-folded
    /// spelling, so it is compared without building either key.
    #[doc(hidden)]
    #[must_use]
    pub fn reference_matches_stored(reference: &str, stored_name: &str) -> bool {
        if reference.contains(['"', '.']) || reference.chars().any(char::is_whitespace) {
            return Self::reference_field_key(reference) == Self::stored_field_key(stored_name);
        }
        is_folded_spelling(reference, stored_name)
    }

    /// Parses a column reference, including a three-part relation qualifier.
    #[doc(hidden)]
    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::parse_inner(raw, false)
    }

    #[doc(hidden)]
    pub fn parse_sql(raw: &str) -> Result<Self, String> {
        Self::parse_inner(raw, true)
    }

    fn parse_inner(raw: &str, sql: bool) -> Result<Self, String> {
        let mut remaining = raw.trim();
        if remaining.is_empty() {
            return Err("empty column reference".to_string());
        }

        let mut components = Vec::new();
        loop {
            remaining = remaining.trim_start();
            if remaining.is_empty() {
                return Err(format!("invalid column reference '{raw}'"));
            }

            let (component, after) = if let Some(body) = remaining.strip_prefix('"') {
                let (value, consumed) = take_delimited_body(body, sql)
                    .ok_or_else(|| format!("unterminated quoted identifier '{raw}'"))?;
                if value.is_empty() {
                    return Err("empty quoted identifier".to_string());
                }
                let after = body[consumed..].trim_start();
                (IdentifierComponent::delimited(value), after)
            } else {
                let end = remaining.find('.').unwrap_or(remaining.len());
                let value = remaining[..end].trim();
                if value.is_empty() || value.contains('"') {
                    return Err(format!("invalid column reference '{raw}'"));
                }
                (
                    IdentifierComponent::undelimited(if sql {
                        super::identifier_text::prefix(value)
                    } else {
                        value
                    }),
                    &remaining[end..],
                )
            };
            components.push(component);
            if components.len() > 4 {
                return Err(format!("unsupported column reference '{raw}'"));
            }

            if after.is_empty() {
                break;
            }
            let Some(next) = after.strip_prefix('.') else {
                return Err(format!("invalid column reference '{raw}'"));
            };
            remaining = next;
        }

        Ok(Self { components })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn from_field_name(name: &str) -> Self {
        Self {
            components: vec![IdentifierComponent::delimited(name)],
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn matches_field_name(&self, name: &str) -> bool {
        // A quoted final component keys as a stored spelling does, and an
        // unquoted one as its ASCII-folded spelling: see `same_stored_field`.
        let component = self
            .components
            .last()
            .expect("column identifier paths contain a component");
        if component.is_delimited() {
            component.value() == name
        } else {
            is_folded_spelling(component.value(), name)
        }
    }

    /// Returns the canonical key used by binder and executor lookup.
    #[doc(hidden)]
    #[must_use]
    pub fn lookup_key(&self) -> String {
        let last = self.components.len() - 1;
        self.components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                if index == last {
                    self.field_lookup_key()
                } else {
                    canonical_identifier_component(&component.value().to_ascii_lowercase())
                }
            })
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Returns the key for the final component, with its SQL folding applied.
    #[doc(hidden)]
    #[must_use]
    pub fn field_lookup_key(&self) -> String {
        let component = self
            .components
            .last()
            .expect("column identifier paths contain a component");
        if component.is_delimited() {
            canonical_identifier_component(component.value())
        } else {
            canonical_identifier_component(&component.value().to_ascii_lowercase())
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn final_name(&self) -> &str {
        self.components
            .last()
            .expect("column identifier paths contain a component")
            .value()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn declared_name(&self) -> String {
        let component = self
            .components
            .last()
            .expect("column identifier paths contain a component");
        if component.is_delimited() {
            component.value().to_string()
        } else {
            component.value().to_ascii_lowercase()
        }
    }

    /// Returns PostgreSQL's implicit output label for this column reference.
    /// Quoted final components keep their declared case; unquoted components
    /// use SQL's folded identifier spelling.
    #[doc(hidden)]
    #[must_use]
    pub fn implicit_output_label(&self) -> String {
        self.declared_name()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_qualified(&self) -> bool {
        self.components.len() > 1
    }

    /// Candidate row keys in qualifier preference order, then the bare field.
    #[doc(hidden)]
    #[must_use]
    pub fn row_lookup_candidates(&self) -> Vec<String> {
        let last = self.components.len() - 1;
        let field = self.final_name();
        let mut candidates = Vec::with_capacity(last + 1);
        for start in 0..last {
            let qualifier = self.components[start..last]
                .iter()
                .map(|component| {
                    cassie_core::catalog::scope::canonical_identifier_component(
                        &component.value().to_ascii_lowercase(),
                    )
                })
                .collect::<Vec<_>>()
                .join(".");
            candidates.push(format!("{qualifier}.{field}"));
        }
        candidates.push(field.to_string());
        candidates
    }

    /// Returns the full identifier path with SQL delimiter syntax removed.
    #[doc(hidden)]
    pub fn display_name(&self) -> String {
        self.components
            .iter()
            .map(IdentifierComponent::value)
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Returns parseable SQL that keeps the exact final column spelling.
    #[doc(hidden)]
    #[must_use]
    pub fn canonical_sql(&self) -> String {
        let last = self.components.len() - 1;
        self.components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                if index == last {
                    format!("\"{}\"", component.value().replace('"', "\"\""))
                } else {
                    cassie_core::catalog::scope::canonical_identifier_component(
                        &component.value().to_ascii_lowercase(),
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(".")
    }
}

/// Whether `name` is `value` with its ASCII letters folded to lower case.
fn is_folded_spelling(value: &str, name: &str) -> bool {
    value.len() == name.len()
        && value
            .bytes()
            .zip(name.bytes())
            .all(|(value, name)| value.to_ascii_lowercase() == name)
}

fn take_delimited_body(body: &str, sql: bool) -> Option<(String, usize)> {
    super::identifier_text::quoted(
        body,
        if sql {
            super::identifier_text::IDENTIFIER_BYTES
        } else {
            usize::MAX
        },
    )
}

#[cfg(test)]
#[path = "column_identifier/matching_tests.rs"]
mod matching_tests;

#[cfg(test)]
mod tests {
    use super::ColumnIdentifierPath;

    #[test]
    fn should_resolve_qualified_delimited_fields_to_the_stored_key() {
        // Arrange
        for (spelling, key) in [
            ("word", "word"),
            ("Ärg", "Ärg"),
            ("MiXeD", r#""MiXeD""#),
            ("a.b", r#""a.b""#),
            ("a b", r#""a b""#),
            (r#"a"b"#, r#""a""b""#),
        ] {
            let reference = format!("APP.{key}");
            // Act
            let stored = ColumnIdentifierPath::stored_field_key(spelling);
            let field = ColumnIdentifierPath::reference_field_key(&reference);
            // Assert
            assert_eq!(stored, key);
            assert_eq!(field, key);
        }
    }

    #[test]
    fn should_fold_only_undelimited_column_components() {
        // Arrange
        let unquoted =
            ColumnIdentifierPath::parse("DB.Schema.Users.Email").expect("column path parses");
        let quoted = ColumnIdentifierPath::parse("DB.Schema.Users.\"Email\"")
            .expect("quoted column path parses");

        // Act
        let unquoted_key = unquoted.lookup_key();
        let quoted_key = quoted.lookup_key();

        // Assert
        assert_eq!(unquoted_key, "db.schema.users.email");
        assert_eq!(quoted_key, "db.schema.users.\"Email\"");
    }

    #[test]
    fn should_encode_a_delimited_column_that_contains_a_dot() {
        // Arrange
        let column = ColumnIdentifierPath::parse("\"a.b\"").expect("column path parses");

        // Act
        let key = column.lookup_key();
        let decoded = ColumnIdentifierPath::parse(&key).expect("encoded key parses");

        // Assert
        assert_eq!(key, "\"a.b\"");
        assert_eq!(decoded.final_name(), "a.b");
        assert!(!decoded.is_qualified());
    }

    #[test]
    fn should_return_every_relation_qualifier_for_a_column_reference() {
        // Arrange
        let column = ColumnIdentifierPath::parse_sql("db_name.schema_name.target.body")
            .expect("qualified column path parses");

        // Act
        let qualifiers = column.namespace_prefix_keys();

        // Assert
        assert_eq!(
            qualifiers,
            vec![
                "db_name.schema_name.target".to_owned(),
                "schema_name.target".to_owned(),
                "target".to_owned(),
            ]
        );
    }

    #[test]
    fn should_format_canonical_sql_without_reescaping_delimited_column_names() {
        // Arrange
        let column = ColumnIdentifierPath::parse("\"odd\"\"name\"").expect("column path parses");

        // Act
        let sql = column.canonical_sql();

        // Assert
        assert_eq!(sql, "\"odd\"\"name\"");
        assert_eq!(
            ColumnIdentifierPath::parse(&sql)
                .expect("canonical SQL parses")
                .final_name(),
            "odd\"name"
        );
    }
}
