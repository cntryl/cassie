//! Visible relation namespaces and name-to-row resolution for SQL binding.

use cassie_sql::column_identifier::ColumnIdentifierPath;
use std::collections::HashSet;
use std::fmt::Write;
use std::hash::BuildHasher;

mod rewrite;

pub use rewrite::rewrite_expression;

/// The visible and physical fields exposed by one relation in a binding scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Namespace {
    /// Name accepted in a SQL qualifier before lowering.
    pub name: String,
    /// Internal row qualifier used after lowering.
    pub qualifier: String,
    /// Ordered pairs of visible field key and physical row field key.
    pub fields: Vec<(String, String)>,
    /// Whether the source has the reserved implicit `_id` identity field.
    pub reserved_identity: bool,
    /// Physical qualifiers hidden by a relation alias.
    pub hidden: Vec<String>,
    /// A generated namespace whose references keep the qualifier and have no field map.
    pub qualifier_only: bool,
}

/// A failed alias mapping or relation reference, before engine error translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasResolutionError {
    /// The name is invalid according to the SQL column identifier parser.
    InvalidReference(String),
    /// The existing planner diagnostic for a relation qualifier failure.
    Planner(String),
    /// The reference matches more than one visible field.
    AmbiguousColumn(String),
    /// The reference names a field hidden by an alias or absent from its relation.
    UndefinedColumn(String),
    /// More positional aliases were supplied than the source exposes.
    TooManyColumnAliases,
}

/// Encodes an alias as the existing internal row qualifier.
///
/// # Panics
/// Panics if formatting a byte into a string fails.
#[must_use]
pub fn qualifier(alias: &str) -> String {
    let name = ColumnIdentifierPath::parse(alias)
        .map_or_else(|_| alias.to_string(), |path| path.declared_name());
    let bytes = name
        .as_bytes()
        .iter()
        .fold(String::new(), |mut bytes, byte| {
            write!(bytes, "{byte:02x}").expect("formatting into a String cannot fail");
            bytes
        });
    format!("__cassie_relation_alias_{bytes}")
}

/// Applies positional aliases while preserving the source's physical field order.
///
/// Each input pair is `(source-visible-name, physical-row-name)`. Positional aliases
/// replace only the corresponding visible-name prefix; all physical names remain
/// unchanged.
///
/// # Errors
///
/// Returns [`AliasResolutionError::TooManyColumnAliases`] when aliases outnumber
/// source fields.
pub fn ordered_fields<'a>(
    fields: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
    aliases: &[String],
) -> Result<Vec<(String, String)>, AliasResolutionError> {
    if aliases.len() > fields.len() {
        return Err(AliasResolutionError::TooManyColumnAliases);
    }
    Ok(fields
        .enumerate()
        .map(|(index, (visible, physical))| {
            (
                aliases
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| ColumnIdentifierPath::stored_field_key(visible)),
                ColumnIdentifierPath::stored_field_key(physical),
            )
        })
        .collect())
}

/// Resolves a reference against one or more visible relation namespaces.
///
/// `single` retains the existing physical-lowering policy for single collection
/// projections. Unknown schema-qualified names are deferred to the engine's catalog
/// validator when they are outside these namespaces.
///
/// # Errors
///
/// Returns a typed resolution error for malformed, ambiguous, hidden, or undefined
/// references, and preserves the planner diagnostic for a hidden relation qualifier.
pub fn resolve_reference(
    name: &str,
    namespaces: &[Namespace],
    single: bool,
) -> Result<String, AliasResolutionError> {
    let path = ColumnIdentifierPath::parse(name).map_err(AliasResolutionError::InvalidReference)?;
    let field = path.field_lookup_key();
    let qualifier = path.namespace_qualifier();
    if path.is_qualified() && qualifier.is_none() {
        if single {
            return Err(AliasResolutionError::Planner(format!(
                "unknown relation qualifier in '{name}'"
            )));
        }
        return Ok(name.to_string());
    }
    if let Some(qualifier) = qualifier {
        if namespaces
            .iter()
            .any(|namespace| namespace.qualifier == qualifier)
        {
            return Ok(name.to_string());
        }
        let Some(namespace) = namespaces
            .iter()
            .find(|namespace| namespace.name == qualifier)
        else {
            if single
                && namespaces
                    .iter()
                    .any(|space| space.hidden.iter().any(|name| name == &qualifier))
            {
                return Err(AliasResolutionError::Planner(format!(
                    "unknown relation qualifier '{qualifier}'"
                )));
            }
            // Catalog schema-qualified names keep the engine's existing authority.
            return Ok(name.to_string());
        };
        if namespace.qualifier_only {
            return Ok(format!("{}.{field}", namespace.qualifier));
        }
        let physical = resolve_field(namespace, &field, name)?
            .ok_or_else(|| AliasResolutionError::UndefinedColumn(name.to_string()))?;
        return Ok(if single {
            physical.to_string()
        } else {
            format!("{}.{}", namespace.qualifier, physical)
        });
    }
    let mut resolved = None;
    for namespace in namespaces {
        if let Some(physical) = resolve_field(namespace, &field, name)? {
            if resolved.is_some() {
                return Err(AliasResolutionError::AmbiguousColumn(name.to_string()));
            }
            resolved = Some((namespace, physical));
        }
    }
    let Some((namespace, physical)) = resolved else {
        if namespaces.iter().any(|space| {
            space
                .fields
                .iter()
                .any(|(visible, physical)| *physical == field && *visible != field)
        }) {
            return Err(AliasResolutionError::UndefinedColumn(name.to_string()));
        }
        return Ok(name.to_string());
    };
    Ok(if single {
        physical.to_string()
    } else {
        format!("{}.{}", namespace.qualifier, physical)
    })
}

/// Resolves against the local namespace first, preserving references supplied by
/// a correlated outer scope when no local namespace claims them.
///
/// # Errors
///
/// Returns the same typed resolution errors as [`resolve_reference`] when no outer
/// field claims the unresolved reference.
pub fn resolve_reference_with_outer(
    name: &str,
    namespaces: &[Namespace],
    single: bool,
    outer_fields: &HashSet<String, impl BuildHasher>,
) -> Result<String, AliasResolutionError> {
    let path = ColumnIdentifierPath::parse(name).map_err(AliasResolutionError::InvalidReference)?;
    if let Some(qualifier) = path.namespace_qualifier() {
        let claimed_here = namespaces
            .iter()
            .any(|space| space.name == qualifier || space.qualifier == qualifier);
        if !claimed_here && outer_fields.contains(&path.lookup_key()) {
            return Ok(name.to_string());
        }
    }
    match resolve_reference(name, namespaces, single) {
        Err(AliasResolutionError::UndefinedColumn(_))
            if !path.is_qualified() && outer_fields.contains(&path.lookup_key()) =>
        {
            Ok(name.to_string())
        }
        result => result,
    }
}

fn resolve_field<'a>(
    namespace: &'a Namespace,
    field: &str,
    name: &str,
) -> Result<Option<&'a str>, AliasResolutionError> {
    let mut matches = namespace
        .fields
        .iter()
        .filter(|(visible, _)| visible == field);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(AliasResolutionError::AmbiguousColumn(name.to_string()));
    }
    if field == "_id" && namespace.reserved_identity {
        return Ok(Some("_id"));
    }
    Ok(first.map(|(_, physical)| physical.as_str()))
}

#[cfg(test)]
mod tests {
    use super::{resolve_reference, resolve_reference_with_outer, AliasResolutionError, Namespace};
    use std::collections::HashSet;

    fn namespace(
        name: &str,
        qualifier: &str,
        fields: &[(&str, &str)],
        reserved_identity: bool,
    ) -> Namespace {
        Namespace {
            name: name.to_owned(),
            qualifier: qualifier.to_owned(),
            fields: fields
                .iter()
                .map(|(visible, physical)| (visible.to_string(), physical.to_string()))
                .collect(),
            reserved_identity,
            hidden: Vec::new(),
            qualifier_only: false,
        }
    }

    #[test]
    fn should_reject_duplicate_fields_before_applying_reserved_identity() {
        // Arrange
        let namespaces = [namespace(
            "a",
            "a_row",
            &[("_id", "left"), ("other", "middle"), ("_id", "right")],
            true,
        )];
        // Act
        let qualified = resolve_reference("A._id", &namespaces, false);
        let bare = resolve_reference("_id", &namespaces, true);
        let unique = resolve_reference("A.other", &namespaces, true);
        // Assert
        assert_eq!(
            qualified,
            Err(AliasResolutionError::AmbiguousColumn("A._id".into()))
        );
        assert_eq!(
            bare,
            Err(AliasResolutionError::AmbiguousColumn("_id".into()))
        );
        assert_eq!(unique, Ok("middle".into()));
    }

    #[test]
    fn should_reject_ambiguous_unqualified_fields() {
        // Arrange
        let namespaces = [
            namespace("left", "left_row", &[("id", "left_id")], false),
            namespace("right", "right_row", &[("id", "right_id")], false),
        ];

        // Act
        let result = resolve_reference("id", &namespaces, false);

        // Assert
        assert_eq!(
            result,
            Err(AliasResolutionError::AmbiguousColumn("id".to_owned()))
        );
    }

    #[test]
    fn should_reject_hidden_physical_fields_after_aliasing() {
        // Arrange
        let namespaces = [namespace(
            "source",
            "source_row",
            &[("visible_id", "physical_id")],
            false,
        )];

        // Act
        let result = resolve_reference("physical_id", &namespaces, false);

        // Assert
        assert_eq!(
            result,
            Err(AliasResolutionError::UndefinedColumn(
                "physical_id".to_owned()
            ))
        );
    }

    #[test]
    fn should_resolve_inner_namespace_given_shadowed_outer_qualifier() {
        // Arrange
        let namespaces = [namespace("item", "item_row", &[("id", "inner_id")], false)];
        let outer_fields = HashSet::from(["item.id".to_owned()]);

        // Act
        let result = resolve_reference_with_outer("item.id", &namespaces, false, &outer_fields);

        // Assert
        assert_eq!(result, Ok("item_row.inner_id".to_owned()));
    }

    #[test]
    fn should_preserve_reserved_identity_after_column_aliasing() {
        // Arrange
        let namespaces = [namespace(
            "source",
            "source_row",
            &[("public_id", "_id")],
            true,
        )];

        // Act
        let result = resolve_reference("source._id", &namespaces, false);

        // Assert
        assert_eq!(result, Ok("source_row._id".to_owned()));
    }

    #[test]
    fn should_apply_partial_column_aliases_in_source_order() {
        // Arrange
        let fields = [("first_name", "first_name"), ("last_name", "last_name")];
        let aliases = ["given_name".to_owned()];

        // Act
        let result = super::ordered_fields(fields.into_iter(), &aliases);

        // Assert
        assert_eq!(
            result,
            Ok(vec![
                ("given_name".to_owned(), "first_name".to_owned()),
                ("last_name".to_owned(), "last_name".to_owned()),
            ])
        );
    }

    #[test]
    fn should_reject_excess_column_aliases() {
        // Arrange
        let fields = [("only_field", "physical_field")];
        let aliases = ["first".to_owned(), "second".to_owned()];

        // Act
        let result = super::ordered_fields(fields.into_iter(), &aliases);

        // Assert
        assert_eq!(result, Err(AliasResolutionError::TooManyColumnAliases));
    }

    #[test]
    fn should_preserve_quoted_alias_qualifier_encoding() {
        // Arrange
        let alias = "\"Mi.x\"";

        // Act
        let result = super::qualifier(alias);

        // Assert
        assert_eq!(result, "__cassie_relation_alias_4d692e78");
    }
}
