//! Discover staged composite probes without allocating their predicate values.

use super::{eligible_composite_index, DmlRowRequest, Expr};
use crate::catalog::CatalogQueryIndexes;
use crate::catalog::IndexMeta;
use crate::executor::{scan, QueryError};
use crate::sql::{ast::BinaryOp, ColumnIdentifierPath};
use crate::types::{row_identity::is_row_identity_column, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_mutations::write::equality::equality_parts;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

pub(super) struct Prefix<'a> {
    pub(super) index: IndexMeta,
    pub(super) keys: AccountedVec<Key<'a>>,
}

pub(super) struct Key<'a> {
    pub(super) expr: &'a Expr,
    pub(super) field: &'a str,
    pub(super) reference: &'a str,
    pub(super) value: Literal<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum Literal<'a> {
    Text(&'a str),
    Integer(i64),
    Float(f64),
    Boolean(bool),
}

impl Literal<'_> {
    pub(super) fn retained_bytes(self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            // With arbitrary_precision, serde_json owns the decimal spelling.
            // The shortest finite binary64 spelling and an i64 each fit in 32 bytes.
            Self::Integer(_) | Self::Float(_) => 32,
            Self::Boolean(_) => 0,
        }
    }

    fn encoded_bytes(self) -> usize {
        match self {
            // Cassie's scalar key codec adds a tag and terminator and can escape each byte.
            Self::Text(text) => text.len().saturating_mul(2).saturating_add(2),
            Self::Integer(_) | Self::Float(_) => 10,
            Self::Boolean(_) => 3,
        }
    }

    pub(super) fn materialize(self) -> serde_json::Value {
        match self {
            Self::Text(text) => serde_json::Value::String(text.to_owned()),
            Self::Integer(number) => serde_json::Value::from(number),
            Self::Float(number) => serde_json::Value::from(number),
            Self::Boolean(boolean) => serde_json::Value::Bool(boolean),
        }
    }
}

pub(super) fn reserve_probe_key_scratch<'a>(
    values: impl IntoIterator<Item = Literal<'a>>,
    controls: &QueryExecutionControls,
) -> Result<QueryMemoryReservation, CassieError> {
    // Cassie's scalar family frame has two escaped 8-byte identities plus framing.
    let mut seek_bytes = 64_usize;
    for value in values {
        controls.check_interruption()?;
        seek_bytes = seek_bytes.saturating_add(value.encoded_bytes());
    }
    // The growing seek Vec may hold twice its encoded length. Its start copy and
    // end copy coexist, with fixed space for the sentinel, data prefix and codec.
    let bytes = seek_bytes
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(512))
        .ok_or_else(|| {
            CassieError::ResourceLimit("staged scalar probe key size overflow".into())
        })?;
    controls.reserve_query_memory(bytes)
}

pub(super) fn select<'a>(
    request: &DmlRowRequest<'a>,
    schema: &'a CollectionSchema,
    filter: &'a Expr,
    controls: &QueryExecutionControls,
) -> Result<Option<Prefix<'a>>, QueryError> {
    let mut best: Option<Prefix<'_>> = None;
    for index in request
        .cassie
        .catalog
        .list_query_indexes(request.table)
        .iter()
    {
        controls.check_interruption()?;
        if !eligible_composite_index(request, index) {
            continue;
        }
        let mut keys = AccountedVec::try_new(controls)?;
        for indexed in &index.fields {
            let Some(field) = schema.field(indexed) else {
                break;
            };
            if is_row_identity_column(&field.name) {
                break;
            }
            let _scratch = controls.reserve_query_memory(scan::identifier_scratch_bytes(
                field.name.len(),
                Some(schema),
            )?)?;
            // Use the same addressable local spelling as the ordinary scalar probe.
            let expected = ColumnIdentifierPath::stored_field_key(&field.name);
            if ColumnIdentifierPath::reference_field_key(&field.name) != expected {
                break;
            }
            let Some(key) = named_equality(
                filter,
                request.params,
                (&field.name, &field.data_type, &expected),
                schema,
                controls,
            )?
            else {
                break;
            };
            keys.try_push_with(0, || key)?;
        }
        if keys.len() >= 2 && best.as_ref().is_none_or(|old| old.keys.len() <= keys.len()) {
            best = Some(Prefix {
                index: index.clone(),
                keys,
            });
        }
    }
    Ok(best)
}

fn named_equality<'a>(
    expression: &'a Expr,
    params: &'a [Value],
    field: (&'a str, &DataType, &str),
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<Option<Key<'a>>, QueryError> {
    controls.check_interruption()?;
    if let Expr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expression
    {
        let left_key = named_equality(left, params, field, schema, controls)?;
        if left_key.is_some() {
            return Ok(left_key);
        }
        return named_equality(right, params, field, schema, controls);
    }
    let Some((reference, argument)) = equality_parts(expression) else {
        return Ok(None);
    };
    let _scratch = controls.reserve_query_memory(scan::identifier_scratch_bytes(
        reference.len(),
        Some(schema),
    )?)?;
    if ColumnIdentifierPath::reference_field_key(reference) != field.2 {
        return Ok(None);
    }
    let value = literal(argument, params).and_then(|literal| exact_key(literal, field.1));
    Ok(value.map(|value| Key {
        expr: expression,
        field: field.0,
        reference,
        value,
    }))
}

fn literal<'a>(expr: &'a Expr, params: &'a [Value]) -> Option<Literal<'a>> {
    Some(match expr {
        Expr::StringLiteral(value) => Literal::Text(value),
        Expr::IntegerLiteral(value) => Literal::Integer(*value),
        Expr::NumberLiteral(value) => Literal::Float(*value),
        Expr::BoolLiteral(value) => Literal::Boolean(*value),
        Expr::Param(index) => match params.get(*index)? {
            Value::String(value) => Literal::Text(value),
            Value::Int64(value) => Literal::Integer(*value),
            Value::Float64(value) => Literal::Float(*value),
            Value::Bool(value) => Literal::Boolean(*value),
            _ => return None,
        },
        _ => return None,
    })
}

fn exact_key<'a>(literal: Literal<'a>, data_type: &DataType) -> Option<Literal<'a>> {
    match (literal, data_type) {
        (Literal::Text(text), DataType::Text | DataType::Varchar { .. })
            if !crate::types::temporal::is_canonical_timestamp_text(text) =>
        {
            Some(literal)
        }
        (Literal::Integer(_), DataType::SmallInt | DataType::Int | DataType::BigInt)
        | (Literal::Boolean(_), DataType::Boolean) => Some(literal),
        (Literal::Integer(number), DataType::Float) => {
            // A single native prefix cannot cover both signs of zero.
            crate::types::numeric::exact_i64_to_f64(number)
                .filter(|number| *number != 0.0)
                .map(Literal::Float)
        }
        (Literal::Float(number), DataType::Float) if number.is_finite() && number != 0.0 => {
            Some(literal)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use cassie_storage::key_codec::{append_scalar_value, encode_prefix};
    use cntryl_lexkey::LexKey;

    use super::{reserve_probe_key_scratch, Literal};
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

    fn controls_with_budget(bytes: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    }

    #[test]
    fn should_admit_escaped_staged_probe_bounds() {
        // Arrange
        let text = "\0".repeat(1024);
        let values = [
            Literal::Text(&text),
            Literal::Integer(i64::MIN),
            Literal::Float(-1.25),
            Literal::Boolean(true),
        ];
        let family = encode_prefix(b"\x11", &[&0_u64.to_be_bytes(), &1_u64.to_be_bytes()]);
        let mut seek = family.clone();
        for value in values {
            append_scalar_value(&mut seek, &value.materialize()).unwrap();
        }
        let start = seek.clone();
        let end = LexKey::prefix_end(&seek);
        let occupied = family.capacity() + seek.capacity() + start.capacity() + end.capacity();
        let probe = controls_with_budget(32 * 1024);
        let measured = reserve_probe_key_scratch(values, &probe).unwrap();
        let bytes = probe.current_query_memory_bytes();
        drop(measured);
        let at_limit = controls_with_budget(bytes);
        let below_limit = controls_with_budget(bytes - 1);

        // Act
        let reservation = reserve_probe_key_scratch(values, &at_limit).unwrap();
        let rejected = reserve_probe_key_scratch(values, &below_limit);

        // Assert
        assert!(bytes >= occupied);
        assert_eq!(at_limit.current_query_memory_bytes(), bytes);
        assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
        assert_eq!(below_limit.current_query_memory_bytes(), 0);
        drop(reservation);
        assert_eq!(at_limit.current_query_memory_bytes(), 0);
    }
}
