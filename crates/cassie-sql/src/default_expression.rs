//! Pure recognition and canonical spelling for supported volatile defaults.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolatileDefault {
    Now,
    CurrentTimestamp,
    LocalTimestamp,
    CurrentDate,
    LocalTime,
    CurrentTime,
    RandomUuid,
}

impl VolatileDefault {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        // `DEFAULT (now())` names the same function; only exact names match
        // below, so peeling outer parentheses cannot admit an expression.
        let mut unwrapped = normalized.as_str();
        while let Some(inner) = unwrapped
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            unwrapped = inner;
        }
        let without_precision = strip_precision(unwrapped);
        match without_precision {
            "now()" => Some(Self::Now),
            "current_timestamp" => Some(Self::CurrentTimestamp),
            "localtimestamp" => Some(Self::LocalTimestamp),
            "current_date" => Some(Self::CurrentDate),
            "localtime" => Some(Self::LocalTime),
            "current_time" => Some(Self::CurrentTime),
            "gen_random_uuid()" => Some(Self::RandomUuid),
            _ => None,
        }
    }

    #[must_use]
    pub const fn canonical(self) -> &'static str {
        match self {
            Self::Now => "now()",
            Self::CurrentTimestamp => "CURRENT_TIMESTAMP",
            Self::LocalTimestamp => "LOCALTIMESTAMP",
            Self::CurrentDate => "CURRENT_DATE",
            Self::LocalTime => "LOCALTIME",
            Self::CurrentTime => "CURRENT_TIME",
            Self::RandomUuid => "gen_random_uuid()",
        }
    }
}

/// Drops the precision suffix from a clock expression.
fn strip_precision(normalized: &str) -> &str {
    let Some(open) = normalized.find('(') else {
        return normalized;
    };
    let (name, rest) = normalized.split_at(open);
    let digits = rest
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or_default();
    if matches!(
        name,
        "current_timestamp" | "localtimestamp" | "current_time" | "localtime"
    ) && !digits.is_empty()
        && digits.chars().all(|character| character.is_ascii_digit())
    {
        name
    } else {
        normalized
    }
}

/// Row-independent defaults that can be folded at DDL binding time. The
/// parser represents an array constructor as a function with constant inputs.
#[must_use]
pub fn is_constant<A>(expression: &crate::ast::Expr<A>) -> bool {
    use crate::ast::Expr;
    !expression.any_descendant_or_self(&mut |node| match node {
        Expr::Column(_) | Expr::Exists(_) | Expr::Subquery(_) | Expr::Param(_) => true,
        Expr::Function(call) => ![
            crate::ast::ARRAY_CONSTRUCTOR_FUNCTION,
            "coalesce",
            "greatest",
            "least",
            "nullif",
        ]
        .iter()
        .any(|name| call.name.eq_ignore_ascii_case(name)),
        _ => false,
    })
}

/// Returns the canonical stored expression for a supported volatile column default.
#[must_use]
pub fn parse_volatile_default_expression(raw: &str) -> Option<String> {
    VolatileDefault::parse(raw).map(|default| default.canonical().to_string())
}

/// The two JSON defaults whose cached literal is JSON null. A JSON
/// serialization of `Option<Value>` loses the distinction between that literal
/// and an absent cached value, so retain the exact SQL spelling as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonNullDefault {
    Sql,
    Document,
}

#[must_use]
pub fn json_null_default(expression: &str) -> Option<JsonNullDefault> {
    match expression {
        "NULL::json" | "NULL::jsonb" => Some(JsonNullDefault::Sql),
        "'null'::json" | "'null'::jsonb" => Some(JsonNullDefault::Document),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_volatile_default_expression;

    #[test]
    fn should_recognize_parenthesized_volatile_default() {
        // Arrange
        let spellings = ["(now())", "((CURRENT_DATE))", "(now()) + (now())"];

        // Act
        let canonical = spellings
            .iter()
            .map(|spelling| parse_volatile_default_expression(spelling))
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(
            canonical,
            vec![
                Some("now()".to_string()),
                Some("CURRENT_DATE".to_string()),
                None
            ]
        );
    }
}
