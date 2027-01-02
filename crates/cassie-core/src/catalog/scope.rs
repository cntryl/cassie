use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DEFAULT_SCHEMA: &str = "public";
pub const PG_CATALOG_SCHEMA: &str = "pg_catalog";
pub const INFORMATION_SCHEMA: &str = "information_schema";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DatabaseMeta {
    pub name: String,
    pub description: Option<String>,
    /// Stable physical Midge column-family name. This is intentionally opaque and
    /// must not be derived from the logical database name so logical renames do
    /// not require a data-plane rewrite.
    pub physical_family: String,
}

impl DatabaseMeta {
    #[must_use]
    pub fn new(name: impl Into<String>, description: Option<String>) -> Self {
        Self {
            name: name.into(),
            description,
            physical_family: new_physical_family_name(),
        }
    }

    #[must_use]
    pub fn with_physical_family(
        name: impl Into<String>,
        description: Option<String>,
        physical_family: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description,
            physical_family: physical_family.into(),
        }
    }
}

fn new_physical_family_name() -> String {
    format!("db-{}", Uuid::new_v4().simple())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SchemaId {
    pub database: String,
    pub schema: String,
}

impl SchemaId {
    #[must_use]
    pub fn new(database: impl Into<String>, schema: impl Into<String>) -> Self {
        Self {
            database: database.into(),
            schema: schema.into(),
        }
    }

    #[must_use]
    pub fn canonical_name(&self) -> String {
        canonical_schema_name(&self.database, &self.schema)
    }

    #[must_use]
    pub fn relation(&self, name: impl Into<String>) -> RelationId {
        RelationId::new(self.database.clone(), self.schema.clone(), name)
    }

    #[must_use]
    pub fn parse_canonical(raw: &str) -> Option<Self> {
        let ParsedName::SchemaQualified { schema, name } = parse_name(raw).ok()? else {
            return None;
        };
        Some(Self::new(schema, name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RelationId {
    pub database: String,
    pub schema: String,
    pub name: String,
}

impl RelationId {
    #[must_use]
    pub fn new(
        database: impl Into<String>,
        schema: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            database: database.into(),
            schema: schema.into(),
            name: name.into(),
        }
    }

    #[must_use]
    pub fn canonical_name(&self) -> String {
        canonical_relation_name(&self.database, &self.schema, &self.name)
    }

    #[must_use]
    pub fn schema_id(&self) -> SchemaId {
        SchemaId::new(self.database.clone(), self.schema.clone())
    }

    #[must_use]
    pub fn parse_canonical(raw: &str) -> Option<Self> {
        let ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } = parse_name(raw).ok()?
        else {
            return None;
        };
        Some(Self::new(database, schema, name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedName {
    Unqualified(String),
    SchemaQualified {
        schema: String,
        name: String,
    },
    DatabaseQualified {
        database: String,
        schema: String,
        name: String,
    },
}

/// Whether a schema holds the temporary tables of a session: `pg_temp_N`.
#[must_use]
pub fn is_temporary_schema(schema: &str) -> bool {
    schema.strip_prefix("pg_temp_").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit())
    })
}

#[must_use]
pub fn canonical_schema_name(database: &str, schema: &str) -> String {
    format!(
        "{}.{}",
        canonical_identifier_component(database),
        canonical_identifier_component(schema)
    )
}

#[must_use]
pub fn canonical_relation_name(database: &str, schema: &str, name: &str) -> String {
    format!(
        "{}.{}.{}",
        canonical_identifier_component(database),
        canonical_identifier_component(schema),
        canonical_identifier_component(name)
    )
}

/// Whether `raw` is a three-part relation path that [`canonical_relation_name`]
/// spells exactly as given: unquoted, already folded, and untrimmed. Callers
/// skip re-parsing such paths, which are what the catalog stores.
#[must_use]
#[inline]
pub fn is_canonical_relation_path(raw: &str) -> bool {
    let mut dots = 0_usize;
    let mut component_len = 0_usize;
    for character in raw.chars() {
        if character == '.' {
            if component_len == 0 {
                return false;
            }
            dots += 1;
            component_len = 0;
        } else if character == '"' || character.is_whitespace() || character.is_ascii_uppercase() {
            return false;
        } else {
            component_len += 1;
        }
    }
    dots == 2 && component_len > 0
}

#[must_use]
pub fn canonical_identifier_component(name: &str) -> String {
    // Upper-case letters only survive in a quoted identifier, so the canonical
    // spelling quotes them; re-parsing it must not fold them away.
    if name.contains(['.', '"'])
        || name.chars().any(char::is_whitespace)
        || name.chars().any(|character| character.is_ascii_uppercase())
    {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}

#[must_use]
pub fn local_name(raw: &str) -> String {
    match parse_name(raw) {
        Ok(
            ParsedName::Unqualified(name)
            | ParsedName::SchemaQualified { name, .. }
            | ParsedName::DatabaseQualified { name, .. },
        ) => name,
        Err(_) => raw.to_string(),
    }
}

#[must_use]
pub fn qualifier_variants(raw: &str) -> Vec<String> {
    let normalized = raw.trim();
    let Ok(parts) = split_identifier_path(normalized) else {
        return vec![normalized.to_ascii_lowercase()];
    };

    let mut variants = Vec::with_capacity(parts.len());
    for start in 0..parts.len() {
        let variant = parts[start..]
            .iter()
            .map(|part| canonical_identifier_component(&part.to_ascii_lowercase()))
            .collect::<Vec<_>>()
            .join(".");
        if !variant.is_empty() {
            variants.push(variant);
        }
    }
    variants
}

/// Returns the fully qualified schema that owns `raw`.
///
/// Only a three-part `database.schema.name` carries its database; a two-part
/// `schema.name` depends on the session database and yields `None`.
#[must_use]
pub fn parent_schema(raw: &str) -> Option<SchemaId> {
    match parse_name(raw).ok()? {
        ParsedName::DatabaseQualified {
            database,
            schema,
            name: _,
        } => Some(SchemaId::new(database, schema)),
        ParsedName::SchemaQualified { .. } | ParsedName::Unqualified(_) => None,
    }
}

/// Derives a sibling object name that keeps every qualifier of `base`.
#[must_use]
pub fn derive_scoped_name(base: &str, derived_local_name: impl FnOnce(&str) -> String) -> String {
    match parse_name(base) {
        Ok(ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        }) => canonical_relation_name(&database, &schema, &derived_local_name(&name)),
        Ok(ParsedName::SchemaQualified { schema, name }) => {
            format!("{schema}.{}", derived_local_name(&name))
        }
        Ok(ParsedName::Unqualified(_)) | Err(_) => derived_local_name(base),
    }
}

#[must_use]
pub fn relation_database_name(raw: &str) -> Option<String> {
    if !raw.contains('"') {
        // Validate the three unquoted components; allocate only the first.
        let mut parts = raw.trim().split('.').map(str::trim);
        let (Some(database), Some(schema), Some(name), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        return (!database.is_empty() && !schema.is_empty() && !name.is_empty())
            .then(|| database.to_ascii_lowercase());
    }
    RelationId::parse_canonical(raw).map(|relation| relation.database)
}

/// The relation that `raw` names, in `database`: whatever database `raw` names is
/// replaced, and a bare name is in the default schema. `None` for a text that is
/// not a relation name.
#[must_use]
pub fn relation_name_in_database(raw: &str, database: &str) -> Option<String> {
    let (schema, name) = match parse_name(raw).ok()? {
        ParsedName::Unqualified(name) => (DEFAULT_SCHEMA.to_owned(), name),
        ParsedName::SchemaQualified { schema, name }
        | ParsedName::DatabaseQualified { schema, name, .. } => (schema, name),
    };
    Some(canonical_relation_name(database, &schema, &name))
}

#[must_use]
pub fn relation_schema_name(raw: &str) -> String {
    RelationId::parse_canonical(raw)
        .map_or_else(|| DEFAULT_SCHEMA.to_string(), |relation| relation.schema)
}

#[must_use]
pub fn schema_database_name(raw: &str) -> Option<String> {
    SchemaId::parse_canonical(raw).map(|schema| schema.database)
}

#[must_use]
pub fn relation_belongs_to_database(raw: &str, database: &str) -> bool {
    relation_database_name(raw).is_none_or(|name| name.eq_ignore_ascii_case(database))
}

#[must_use]
pub fn schema_belongs_to_database(raw: &str, database: &str) -> bool {
    schema_database_name(raw).is_none_or(|name| name.eq_ignore_ascii_case(database))
}

#[must_use]
pub fn name_matches(stored: &str, requested: &str) -> bool {
    if stored == requested {
        return true;
    }

    // Ordinary catalog keys can compare borrowed components. Quoted paths
    // still use the parser to preserve dots, escaping, and case inside quotes.
    if !stored.contains('"') && !requested.contains('"') {
        let mut stored = stored.rsplit('.').map(str::trim);
        for requested in requested.rsplit('.').map(str::trim) {
            if requested.is_empty()
                || !stored
                    .next()
                    .is_some_and(|part| part.eq_ignore_ascii_case(requested))
            {
                return false;
            }
        }
        return stored.all(|part| !part.is_empty());
    }

    let Ok(stored_parts) = split_identifier_path(stored) else {
        return false;
    };
    let Ok(requested_parts) = split_identifier_path(requested) else {
        return false;
    };
    if requested_parts.len() > stored_parts.len() {
        return false;
    }

    stored_parts
        .iter()
        .rev()
        .zip(requested_parts.iter().rev())
        .all(|(left, right)| left == right)
}

#[must_use]
pub fn is_reserved_namespace(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        INFORMATION_SCHEMA | PG_CATALOG_SCHEMA | DEFAULT_SCHEMA
    )
}

#[must_use]
pub fn is_system_schema(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        INFORMATION_SCHEMA | PG_CATALOG_SCHEMA
    )
}

/// # Errors
///
/// Returns an error when a dotted identifier path is malformed.
pub fn split_identifier_path(raw: &str) -> Result<Vec<String>, String> {
    if !raw.contains('"') {
        return split_unquoted_identifier_path(raw);
    }
    split_quoted_identifier_path(raw)
}

/// The unquoted case of [`split_identifier_path`]: each dotted component is
/// trimmed, must be non-empty, and folds to ASCII lower case.
fn split_unquoted_identifier_path(raw: &str) -> Result<Vec<String>, String> {
    raw.trim()
        .split('.')
        .map(|part| {
            let part = part.trim();
            if part.is_empty() {
                Err(format!("invalid qualified name '{raw}'"))
            } else {
                Ok(part.to_ascii_lowercase())
            }
        })
        .collect()
}

/// The general [`split_identifier_path`], which honors quoted components.
fn split_quoted_identifier_path(raw: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = raw.trim().chars().peekable();
    let mut in_quotes = false;
    let mut quoted_component = false;
    let mut closed_quote = false;

    while let Some(character) = chars.next() {
        if in_quotes {
            if character == '"' {
                if chars.peek().is_some_and(|next| *next == '"') {
                    current.push('"');
                    let _ = chars.next();
                } else {
                    in_quotes = false;
                    closed_quote = true;
                }
            } else {
                current.push(character);
            }
            continue;
        }

        match character {
            '"' => {
                if closed_quote || !current.trim().is_empty() {
                    return Err(format!("invalid qualified name '{raw}'"));
                }
                current.clear();
                quoted_component = true;
                in_quotes = true;
            }
            '.' => {
                let part = if quoted_component {
                    current.as_str()
                } else {
                    current.trim()
                };
                if part.is_empty() {
                    return Err(format!("invalid qualified name '{raw}'"));
                }
                parts.push(if quoted_component {
                    part.to_string()
                } else {
                    part.to_ascii_lowercase()
                });
                current.clear();
                quoted_component = false;
                closed_quote = false;
            }
            character if closed_quote && character.is_whitespace() => {}
            _ if closed_quote => {
                return Err(format!("invalid qualified name '{raw}'"));
            }
            _ => current.push(character),
        }
    }

    if in_quotes {
        return Err(format!("unterminated quoted identifier '{raw}'"));
    }

    let part = if quoted_component {
        current.as_str()
    } else {
        current.trim()
    };
    if part.is_empty() {
        return Err(format!("invalid qualified name '{raw}'"));
    }
    // An unquoted identifier folds to lower case; a quoted one keeps its case.
    parts.push(if quoted_component {
        part.to_string()
    } else {
        part.to_ascii_lowercase()
    });
    Ok(parts)
}

/// # Errors
///
/// Returns an error when the identifier path is malformed or too deep.
pub fn parse_name(raw: &str) -> Result<ParsedName, String> {
    let mut parts = split_identifier_path(raw)?.into_iter();
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(name), None, None, None) => Ok(ParsedName::Unqualified(name)),
        (Some(schema), Some(name), None, None) => Ok(ParsedName::SchemaQualified { schema, name }),
        (Some(database), Some(schema), Some(name), None) => Ok(ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        }),
        _ => Err(format!("unsupported qualified name '{raw}'")),
    }
}

#[cfg(test)]
#[path = "scope_fast_path_tests.rs"]
mod fast_path_tests;

#[cfg(test)]
mod tests {
    use super::{
        canonical_relation_name, derive_scoped_name, name_matches, parent_schema, parse_name,
        qualifier_variants, relation_name_in_database, split_identifier_path, ParsedName,
        RelationId, SchemaId,
    };

    /// Refs #2947
    #[test]
    fn should_place_every_spelling_of_a_relation_in_the_database() {
        // Arrange
        let names = [
            "t_id_seq",
            "sales.t_id_seq",
            "postgres.sales.\"T_id_seq\"",
            "\"Tab\"_id_seq",
        ];

        // Act
        let placed = names.map(|name| relation_name_in_database(name, "copy"));

        // Assert
        let expected = [
            Some("copy.public.t_id_seq"),
            Some("copy.sales.t_id_seq"),
            Some("copy.sales.\"T_id_seq\""),
            None,
        ];
        assert_eq!(placed, expected.map(|name| name.map(str::to_owned)));
    }

    #[test]
    fn should_match_catalog_path_suffixes() {
        // Arrange
        let cases = [
            ("  tenant . REPORTING . Orders ", "reporting. orders", true),
            ("tenant.reporting.orders", "other.reporting.orders", false),
            ("reporting.orders", "tenant.reporting.orders", false),
            ("tenant..orders", "orders", false),
            ("tenant.orders", "orders.", false),
            ("Tenant. CAFé", "café", true),
            ("tenant.café", "CAFÉ", false),
            ("tenant..orders", "tenant..orders", true),
            (
                r#""tenant.db".reporting."Orders.Archive""#,
                r#""Orders.Archive""#,
                true,
            ),
            (r#"tenant.reporting."Orders""#, "orderS", false),
        ];

        // Act
        let outcomes = cases.map(|(stored, requested, _)| name_matches(stored, requested));

        // Assert
        assert_eq!(outcomes, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn should_keep_schema_qualifier_when_deriving_from_two_part_name() {
        // Arrange
        let base = "reporting.orders";

        // Act
        let derived = derive_scoped_name(base, |local| format!("{local}_id_seq"));

        // Assert
        assert_eq!(derived, "reporting.orders_id_seq");
        assert_eq!(parent_schema(base), None);
    }

    #[test]
    fn should_keep_full_qualifier_when_deriving_from_three_part_name() {
        // Arrange
        let base = "tenant_db.reporting.orders";

        // Act
        let derived = derive_scoped_name(base, |local| format!("{local}_id_seq"));

        // Assert
        assert_eq!(derived, "tenant_db.reporting.orders_id_seq");
        assert_eq!(
            parent_schema(base),
            Some(SchemaId::new("tenant_db", "reporting"))
        );
    }

    #[test]
    fn should_parse_quoted_identifier_paths() {
        // Arrange
        let raw = r#""tenant.db"."reporting"."orders.archive""#;

        // Act
        let parsed = split_identifier_path(raw).expect("identifier path");

        // Assert
        assert_eq!(parsed, vec!["tenant.db", "reporting", "orders.archive"]);
    }

    #[test]
    fn should_parse_canonical_relation_name() {
        // Arrange
        let raw = "tenant_db.reporting.orders";

        // Act
        let parsed = RelationId::parse_canonical(raw).expect("relation id");

        // Assert
        assert_eq!(parsed, RelationId::new("tenant_db", "reporting", "orders"));
        assert_eq!(parsed.schema_id(), SchemaId::new("tenant_db", "reporting"));
        assert_eq!(
            parsed.canonical_name(),
            canonical_relation_name("tenant_db", "reporting", "orders")
        );
    }

    #[test]
    fn should_round_trip_canonical_relation_names_with_escaped_components() {
        // Arrange
        let expected = RelationId::new("tenant.db", "reporting", "orders \"archive\" ");

        // Act
        let canonical = expected.canonical_name();
        let parsed = RelationId::parse_canonical(&canonical).expect("escaped relation id");

        // Assert
        assert_eq!(canonical, r#""tenant.db".reporting."orders ""archive"" ""#);
        assert_eq!(parsed, expected);
    }

    #[test]
    fn should_distinguish_name_depths() {
        // Arrange
        let one = parse_name("orders").expect("unqualified");
        let two = parse_name("reporting.orders").expect("schema-qualified");
        let three = parse_name("tenant_db.reporting.orders").expect("database-qualified");

        // Act
        // Assert
        assert_eq!(one, ParsedName::Unqualified("orders".to_string()));
        assert_eq!(
            two,
            ParsedName::SchemaQualified {
                schema: "reporting".to_string(),
                name: "orders".to_string(),
            }
        );
        assert_eq!(
            three,
            ParsedName::DatabaseQualified {
                database: "tenant_db".to_string(),
                schema: "reporting".to_string(),
                name: "orders".to_string(),
            }
        );
    }

    #[test]
    fn should_return_qualifier_suffix_variants_for_canonical_relation_names() {
        // Arrange
        let raw = "tenant_db.reporting.orders";

        // Act
        let variants = qualifier_variants(raw);

        // Assert
        assert_eq!(
            variants,
            vec![
                "tenant_db.reporting.orders".to_string(),
                "reporting.orders".to_string(),
                "orders".to_string(),
            ]
        );
    }

    #[test]
    fn should_preserve_quoted_component_boundaries_in_relation_qualifiers() {
        // Arrange
        let raw = r#"postgres.public."triage.dot""#;

        // Act
        let variants = qualifier_variants(raw);

        // Assert
        assert_eq!(
            variants,
            vec![
                r#"postgres.public."triage.dot""#.to_string(),
                r#"public."triage.dot""#.to_string(),
                r#""triage.dot""#.to_string(),
            ]
        );
    }
}
