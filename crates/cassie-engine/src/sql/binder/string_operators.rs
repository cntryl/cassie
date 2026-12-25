//! Resolve text and BYTEA concatenation before their shared carriers are evaluated.
use super::temporal_arrays;
use crate::sql::ast::{BinaryOp, CastIdentity, Expr};
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_runtime::CassieError;

pub(super) fn resolve(
    op: &mut BinaryOp,
    left: Option<&DataType>,
    right: Option<&DataType>,
) -> Result<(), CassieError> {
    if *op == BinaryOp::Concat
        && [left, right]
            .into_iter()
            .flatten()
            .any(|kind| matches!(kind, DataType::Array(_)))
    {
        return Ok(());
    }
    if *op == BinaryOp::ByteaConcat {
        if [left, right]
            .into_iter()
            .flatten()
            .any(|kind| !matches!(kind, DataType::Bytea | DataType::Null))
        {
            return Err(CassieError::Planner(
                "resolved BYTEA concatenation does not match its operand types".into(),
            ));
        }
        return Ok(());
    }
    if (left == Some(&DataType::Bytea) || right == Some(&DataType::Bytea))
        && [left, right]
            .into_iter()
            .flatten()
            .all(|kind| matches!(kind, DataType::Bytea | DataType::Null))
    {
        *op = BinaryOp::ByteaConcat;
        return Ok(());
    }
    if left == Some(&DataType::Json) || right == Some(&DataType::Json) {
        return Err(CassieError::Execution(
            "operator does not exist: json || incompatible operands".into(),
        ));
    }
    if left == Some(&DataType::Jsonb) || right == Some(&DataType::Jsonb) {
        if [left, right]
            .into_iter()
            .flatten()
            .all(|kind| matches!(kind, DataType::Jsonb | DataType::Null))
            && (left == right
                || left.is_none_or(|kind| *kind == DataType::Null)
                || right.is_none_or(|kind| *kind == DataType::Null))
        {
            return Ok(());
        }
        return Err(CassieError::Execution(
            "operator does not exist: jsonb || incompatible operands".into(),
        ));
    }
    // `||` takes any type beside text and concatenates what both cast to.
    if left.is_some_and(|kind| !is_text(kind)) && right.is_some_and(|kind| !is_text(kind)) {
        return Err(CassieError::Execution(
            "operator does not exist: non-text || non-text".into(),
        ));
    }
    Ok(())
}

fn is_text(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Text
            | DataType::Varchar { .. }
            | DataType::Char { .. }
            | DataType::Name
            | DataType::Null
    )
}

/// Whether `expression` is text by its type, and not a literal that takes the
/// type of the other operand. The initial binding does not know the type of a
/// parameter and reports `Null`, which says nothing about the overload.
pub(super) fn is_typed_text(expression: &Expr, data_type: Option<&DataType>) -> bool {
    !matches!(expression, Expr::StringLiteral(_) | Expr::Null)
        && data_type.is_some_and(|kind| *kind != DataType::Null && is_text(kind))
}

/// Keep unknown literal origin until the BYTEA versus text overload is chosen.
pub(super) fn qualify(
    left: &mut Expr,
    op: &BinaryOp,
    right: &mut Expr,
    left_type: Option<&DataType>,
    right_type: Option<&DataType>,
) {
    if *op != BinaryOp::Concat {
        return;
    }
    let array_type = [left_type, right_type]
        .into_iter()
        .flatten()
        .find(|kind| matches!(kind, DataType::Array(_)));
    if let Some(array_type) = array_type {
        let kinds = [left_type, right_type].into_iter().flatten();
        let joined = temporal_arrays::joined(array_type, kinds);
        for (operand, kind) in [(left, left_type), (right, right_type)] {
            if !temporal_arrays::fit(operand, kind, &joined) {
                qualify_array_operand(operand, kind, &joined);
            }
        }
        return;
    }
    // Concatenation reads bpchar through its text conversion, dropping only
    // the trailing blanks of the character operand.
    if matches!(left_type, Some(DataType::Char { .. })) {
        cast(left, DataType::Text, left_type.cloned());
    }
    if matches!(right_type, Some(DataType::Char { .. })) {
        cast(right, DataType::Text, right_type.cloned());
    }
    let json_left = left_type.is_some_and(DataType::is_json);
    let json_right = right_type.is_some_and(DataType::is_json);
    // JSON has no document merge. A quoted or untyped partner takes the
    // text overload, while an unknown beside JSONB takes the JSONB overload.
    let text_partner = |document: Option<&DataType>, expr: &Expr, kind: Option<&DataType>| {
        is_typed_text(expr, kind)
            || (document == Some(&DataType::Json)
                && (matches!(expr, Expr::StringLiteral(_) | Expr::Null)
                    || (matches!(expr, Expr::Param(_))
                        && kind.is_none_or(|kind| *kind == DataType::Null))))
    };
    if json_left && text_partner(left_type, right, right_type) {
        cast(left, DataType::Text, left_type.cloned());
        return;
    }
    if json_right && text_partner(right_type, left, left_type) {
        cast(right, DataType::Text, right_type.cloned());
        return;
    }
    let bytea_left = left_type == Some(&DataType::Bytea);
    let bytea_right = right_type == Some(&DataType::Bytea);
    if json_left && matches!(right, Expr::StringLiteral(_)) {
        cast(right, left_type.cloned().unwrap_or(DataType::Jsonb), None);
    } else if json_right && matches!(left, Expr::StringLiteral(_)) {
        cast(left, right_type.cloned().unwrap_or(DataType::Jsonb), None);
    }
    if json_left && !is_json_cast(left) {
        let kind = left_type.cloned().unwrap_or(DataType::Jsonb);
        cast(left, kind.clone(), Some(kind));
    }
    if json_right && !is_json_cast(right) {
        let kind = right_type.cloned().unwrap_or(DataType::Jsonb);
        cast(right, kind.clone(), Some(kind));
    }
    if !json_left && !json_right && bytea_left && matches!(right, Expr::StringLiteral(_)) {
        cast(right, DataType::Bytea, None);
    } else if !json_left && !json_right && bytea_right && matches!(left, Expr::StringLiteral(_)) {
        cast(left, DataType::Bytea, None);
    } else if !json_left
        && !json_right
        && bytea_left
        && matches!(right_type, Some(DataType::Text | DataType::Varchar { .. }))
    {
        cast(left, DataType::Text, Some(DataType::Bytea));
    } else if !json_left
        && !json_right
        && bytea_right
        && matches!(left_type, Some(DataType::Text | DataType::Varchar { .. }))
    {
        cast(right, DataType::Text, Some(DataType::Bytea));
    }
}

/// Whether arrays of the two element types join. Any two number types have a
/// common one. `CHAR(n)` pads its values, so it joins only with itself.
pub(super) fn joinable_elements(left: &DataType, right: &DataType) -> bool {
    let string = |kind: &DataType| {
        matches!(
            kind.flattened(),
            DataType::Text | DataType::Varchar { .. } | DataType::Name
        )
    };
    let number = |kind: &DataType| {
        matches!(
            kind.flattened(),
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
        )
    };
    left == right || (number(left) && number(right)) || (string(left) && string(right))
}

fn qualify_array_operand(expression: &mut Expr, kind: Option<&DataType>, array: &DataType) {
    let untyped = kind.is_none_or(|kind| *kind == DataType::Null);
    // A parameter may be an element of the array. The pass that knows its type
    // casts it.
    if untyped && matches!(expression, Expr::Param(_)) {
        return;
    }
    let unknown = untyped || matches!(expression, Expr::StringLiteral(_) | Expr::Null);
    let target = if unknown {
        array.clone()
    } else {
        kind.cloned().unwrap_or_else(|| array.clone())
    };
    if matches!(expression, Expr::Cast { data_type, .. } if *data_type == target) {
        return;
    }
    let source = if unknown { None } else { kind.cloned() };
    cast(expression, target, source);
}

fn is_json_cast(expression: &Expr) -> bool {
    matches!(
        expression,
        Expr::Cast {
            data_type: DataType::Json | DataType::Jsonb,
            ..
        }
    )
}

fn cast(expression: &mut Expr, data_type: DataType, source_type: Option<DataType>) {
    *expression = Expr::Cast {
        expr: Box::new(std::mem::replace(expression, Expr::Null)),
        data_type,
        source_type,
        identity: CastIdentity::Scalar,
    };
}

#[cfg(test)]
mod tests {
    use super::{resolve, BinaryOp, DataType};
    #[test]
    fn should_preserve_legacy_concat_given_resolved_bytea_mode_when_operator_metadata_is_serialized(
    ) {
        // Arrange
        let legacy = "\"Concat\"";
        // Act
        let old: BinaryOp = serde_json::from_str(legacy).unwrap();
        let encoded = serde_json::to_string(&BinaryOp::ByteaConcat).unwrap();
        let new: BinaryOp = serde_json::from_str(&encoded).unwrap();
        // Assert
        assert_eq!(old, BinaryOp::Concat);
        assert_eq!(serde_json::to_string(&old).unwrap(), legacy);
        assert_eq!(new, BinaryOp::ByteaConcat);
    }
    #[test]
    fn should_reject_mismatched_types_given_resolved_bytea_mode_when_binding_is_revalidated() {
        // Arrange
        let mut op = BinaryOp::ByteaConcat;
        // Act
        let error = resolve(&mut op, Some(&DataType::Bytea), Some(&DataType::Text));
        // Assert
        assert!(error.is_err());
        assert_eq!(op, BinaryOp::ByteaConcat);
    }
}
