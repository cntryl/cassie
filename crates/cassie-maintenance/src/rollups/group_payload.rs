//! Output payloads for incrementally recomputed rollup groups.

use cassie_catalog::catalog::RollupMeta;

use super::incremental::{
    AggregateAccumulator, AggregateError, AggregateInput, AggregateKind, AggregateSpec, GroupKey,
};
use super::row_identity::bucket_timestamp;

/// Builds the output payload for one recomputed group from its source rows.
///
/// `payload_of` borrows each row's JSON payload so the caller keeps ownership
/// of its row collection and its memory accounting.
///
/// # Errors
///
/// Returns a message when the bucket cannot be formatted, the row count
/// exceeds `int8`, a SUM source is not an integer, a SUM overflows, or the
/// aggregate inputs disagree with the definition.
pub fn aggregate_group_payload<T>(
    meta: &RollupMeta,
    group: &GroupKey,
    rows: &[T],
    payload_of: impl Fn(&T) -> &serde_json::Value,
    aggregates: &[AggregateSpec],
) -> Result<serde_json::Value, String> {
    let bucket = bucket_timestamp(group.bucket_seconds)?;
    let mut payload = serde_json::Map::new();
    payload.insert(meta.bucket_expr.clone(), serde_json::Value::String(bucket));
    payload.insert(
        meta.group_keys[0].clone(),
        serde_json::Value::String(group.partition.clone()),
    );
    let count = i64::try_from(rows.len()).map_err(|_| "rollup count exceeds int8".to_string())?;
    let mut values = AggregateAccumulator::new(aggregates, count);
    for (index, aggregate) in aggregates.iter().enumerate() {
        let field = match &aggregate.kind {
            AggregateKind::Count => continue,
            AggregateKind::Sum(field) | AggregateKind::Min(field) | AggregateKind::Max(field) => {
                field
            }
        };
        let inputs = rows
            .iter()
            .map(|row| match payload_of(row).get(field) {
                None | Some(serde_json::Value::Null) => AggregateInput::Null,
                Some(raw) => raw
                    .as_i64()
                    .map_or(AggregateInput::NonInteger, AggregateInput::Integer),
            });
        values.observe(index, inputs).map_err(|error| match error {
            AggregateError::NonIntegerSource => {
                format!("incremental rollup source field '{field}' is not an integer")
            }
            AggregateError::SumOverflow => "rollup SUM overflow".to_string(),
            AggregateError::InvalidAggregateIndex | AggregateError::CountValueObserved => {
                "incremental rollup aggregate input does not match its definition".to_owned()
            }
        })?;
    }
    for aggregate in values.finish() {
        payload.insert(
            aggregate.alias,
            aggregate.value.map_or(serde_json::Value::Null, |number| {
                serde_json::Value::Number(number.into())
            }),
        );
    }
    Ok(serde_json::Value::Object(payload))
}
