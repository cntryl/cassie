//! Pure decisions used by incremental rollup refresh.

use std::collections::BTreeMap;
use std::mem::size_of;

use cassie_sql::ast::{AggregateQuantifier, Expr};
use cassie_sql::column_identifier::ColumnIdentifierPath;

/// Maximum distinct source groups accepted by one incremental refresh.
pub const MAX_AFFECTED_GROUPS: usize = 256;
const MAX_AFFECTED_GROUP_BYTES: usize = 64 * 1024;
/// Width of the UTC buckets used for incremental time-series index reads.
pub const DAILY_BUCKET_SECONDS: i64 = 86_400;

/// Input to one ordered gate in incremental refresh selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshCheck {
    /// Whether the source write supplied a usable bounded report.
    ChangeReport {
        /// Number of rows recorded in the report.
        row_count: usize,
        /// Whether the storage adapter exceeded its report bound.
        exceeded_limit: bool,
    },
    /// Whether the rollup metadata supports the current incremental format.
    RollupMetadata {
        /// Whether the definition version is supported.
        version_current: bool,
        /// Whether the output key format is supported.
        output_key_current: bool,
        /// Whether the rollup is ready for query use.
        ready: bool,
        /// Number of source rows by which refresh publication lags.
        lag_rows: u64,
    },
    /// Source generation captured by the rollup and observed after the write.
    SourceGeneration {
        /// Source generation stored before applying this write.
        cursor_generation: u64,
        /// Current source collection generation.
        current_generation: u64,
    },
    /// Whether at least one affected group was selected.
    AffectedGroups {
        /// Whether the report selected any groups.
        has_groups: bool,
    },
}

/// Fallback reason selected by an incremental refresh gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// No bounded change report was available for this write.
    ChangeReportUnavailable,
    /// The bounded change report exceeded its configured row limit.
    ChangeReportLimit,
    /// The rollup definition or published state is not current.
    RollupNotCurrent,
    /// The source collection advanced by more than one generation.
    GenerationGap,
    /// The source has no matching time-series index.
    MatchingIndexUnavailable,
    /// At least one stored aggregate is outside the incremental subset.
    UnsupportedRollupDefinition,
    /// The affected group set is invalid or over its bounded admission.
    AffectedGroupLimit,
    /// The change report contained no changed groups.
    NoAffectedGroups,
}

impl FallbackReason {
    /// Returns the stable runtime metric label for this fallback.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChangeReportUnavailable => "change-report-unavailable",
            Self::ChangeReportLimit => "change-report-limit",
            Self::RollupNotCurrent => "rollup-not-current",
            Self::GenerationGap => "generation-gap",
            Self::MatchingIndexUnavailable => "matching-index-unavailable",
            Self::UnsupportedRollupDefinition => "unsupported-rollup-definition",
            Self::AffectedGroupLimit => "affected-group-limit",
            Self::NoAffectedGroups => "no-affected-groups",
        }
    }
}

/// Selects the fallback for one incremental refresh gate.
#[must_use]
pub fn fallback_reason(check: RefreshCheck) -> Option<FallbackReason> {
    match check {
        RefreshCheck::ChangeReport {
            row_count: 0,
            exceeded_limit: false,
        } => Some(FallbackReason::ChangeReportUnavailable),
        RefreshCheck::ChangeReport {
            exceeded_limit: true,
            ..
        } => Some(FallbackReason::ChangeReportLimit),
        RefreshCheck::ChangeReport { .. }
        | RefreshCheck::AffectedGroups { has_groups: true }
        | RefreshCheck::RollupMetadata {
            version_current: true,
            output_key_current: true,
            ready: true,
            lag_rows: 0,
        } => None,
        RefreshCheck::RollupMetadata { .. } => Some(FallbackReason::RollupNotCurrent),
        RefreshCheck::SourceGeneration {
            cursor_generation,
            current_generation,
        } => (cursor_generation.checked_add(1) != Some(current_generation))
            .then_some(FallbackReason::GenerationGap),
        RefreshCheck::AffectedGroups { has_groups: false } => {
            Some(FallbackReason::NoAffectedGroups)
        }
    }
}

/// One fixed UTC bucket and complete grouping tuple affected by a source change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GroupKey {
    /// Inclusive start of the bucket, in Unix seconds.
    pub bucket_seconds: i64,
    /// First grouping value copied from the changed source row.
    pub partition: String,
    /// Second grouping value, when the rollup has a composite partition.
    pub second_partition: Option<String>,
}

impl GroupKey {
    /// Group components in rollup definition order.
    pub fn values(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.partition.as_str()).chain(self.second_partition.as_deref())
    }
}

/// Before and after images of one changed row. The caller can borrow both
/// payloads without decoding or allocating either group key in advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupChange<T> {
    /// Source image before the change.
    pub before: Option<T>,
    /// Source image after the change.
    pub after: Option<T>,
}

/// The distinct groups to recompute and their source row-count deltas.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AffectedGroups {
    deltas: BTreeMap<GroupKey, i64>,
    retained_bytes: usize,
}

impl AffectedGroups {
    /// Returns each affected group and its net row-count delta.
    #[must_use]
    pub fn deltas(&self) -> &BTreeMap<GroupKey, i64> {
        &self.deltas
    }

    /// Returns the accounted bytes retained by the group map.
    #[must_use]
    pub const fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// Returns whether the report contains any affected groups.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.deltas.is_empty()
    }
}

/// Why an affected-group set cannot be incrementally refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AffectedGroupError {
    /// A payload was invalid, arithmetic overflowed, or a bounded limit was exceeded.
    InvalidOrOverLimit,
}

/// Aggregate operation supported by the incremental rollup path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AggregateKind {
    /// Count all source rows.
    Count,
    /// Sum non-null integer values in the named field.
    Sum(String),
    /// Find the minimum non-null integer value in the named field.
    Min(String),
    /// Find the maximum non-null integer value in the named field.
    Max(String),
}

/// One aggregate column supported by incremental refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateSpec {
    /// Stored output column for the aggregate.
    pub alias: String,
    /// Supported aggregate operation and its source field, when applicable.
    pub kind: AggregateKind,
}

/// Stored aggregate definition supplied by the catalog adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredAggregate<'a> {
    /// Persisted expression text to parse as SQL.
    pub expression: &'a str,
    /// Output alias persisted in the rollup definition.
    pub alias: &'a str,
}

/// Source field facts needed to decide whether an aggregate is supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggregateField<'a> {
    /// Source field's catalog spelling.
    pub name: &'a str,
    /// Whether the field has a supported integer SQL type.
    pub is_supported_integer: bool,
}

/// One numeric value read from a source document for an aggregate field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateInput {
    /// A missing or SQL-null source value, ignored by numeric aggregates.
    Null,
    /// An integer source value.
    Integer(i64),
    /// A non-null source value that is not stored as an integer.
    NonInteger,
}

/// Error produced while accumulating incremental aggregate values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateError {
    /// A value was submitted for an aggregate index outside the definition.
    InvalidAggregateIndex,
    /// A value was submitted for `COUNT(*)`, which uses the supplied row count.
    CountValueObserved,
    /// A non-null source field had a non-integer value.
    NonIntegerSource,
    /// An integer `SUM` exceeded the signed 64-bit result range.
    SumOverflow,
}

/// One computed aggregate output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateOutput {
    /// Stored output alias.
    pub alias: String,
    /// Computed integer value, or `None` for an empty SUM/MIN/MAX result.
    pub value: Option<i64>,
}

#[derive(Debug, Default)]
struct AggregateValue {
    sum: Option<i64>,
    min: Option<i64>,
    max: Option<i64>,
}

/// Incrementally accumulates integer aggregate values for one group.
pub struct AggregateAccumulator<'a> {
    aggregates: &'a [AggregateSpec],
    row_count: i64,
    values: BTreeMap<String, AggregateValue>,
}

impl<'a> AggregateAccumulator<'a> {
    /// Creates an accumulator with the already checked source row count.
    #[must_use]
    pub fn new(aggregates: &'a [AggregateSpec], row_count: i64) -> Self {
        Self {
            aggregates,
            row_count,
            values: aggregates
                .iter()
                .map(|aggregate| (aggregate.alias.clone(), AggregateValue::default()))
                .collect(),
        }
    }

    /// Accumulates one column in source order with one alias lookup.
    ///
    /// # Errors
    /// Returns an error when `index` is invalid, when COUNT receives an input,
    /// when a non-integer value is supplied, or when SUM overflows.
    pub fn observe(
        &mut self,
        index: usize,
        inputs: impl IntoIterator<Item = AggregateInput>,
    ) -> Result<(), AggregateError> {
        let aggregate = self
            .aggregates
            .get(index)
            .ok_or(AggregateError::InvalidAggregateIndex)?;
        if matches!(&aggregate.kind, AggregateKind::Count) {
            return Err(AggregateError::CountValueObserved);
        }
        let value = self
            .values
            .get_mut(&aggregate.alias)
            .ok_or(AggregateError::InvalidAggregateIndex)?;
        for input in inputs {
            let number = match input {
                AggregateInput::Null => continue,
                AggregateInput::Integer(number) => number,
                AggregateInput::NonInteger => return Err(AggregateError::NonIntegerSource),
            };
            match &aggregate.kind {
                AggregateKind::Count => return Err(AggregateError::CountValueObserved),
                AggregateKind::Sum(_) => {
                    value.sum = Some(
                        value
                            .sum
                            .unwrap_or_default()
                            .checked_add(number)
                            .ok_or(AggregateError::SumOverflow)?,
                    );
                }
                AggregateKind::Min(_) => {
                    value.min = Some(value.min.map_or(number, |current| current.min(number)));
                }
                AggregateKind::Max(_) => {
                    value.max = Some(value.max.map_or(number, |current| current.max(number)));
                }
            }
        }
        Ok(())
    }

    /// Finishes accumulation in definition order.
    pub fn finish(self) -> impl Iterator<Item = AggregateOutput> + 'a {
        let row_count = self.row_count;
        let values = self.values;
        self.aggregates
            .iter()
            .map(move |aggregate| AggregateOutput {
                alias: aggregate.alias.clone(),
                value: match (&aggregate.kind, values.get(&aggregate.alias)) {
                    (AggregateKind::Count, _) => Some(row_count),
                    (AggregateKind::Sum(_), Some(value)) => value.sum,
                    (AggregateKind::Min(_), Some(value)) => value.min,
                    (AggregateKind::Max(_), Some(value)) => value.max,
                    (
                        AggregateKind::Sum(_) | AggregateKind::Min(_) | AggregateKind::Max(_),
                        None,
                    ) => None,
                },
            })
    }
}

/// Computes the inclusive start of a UTC daily bucket for Unix seconds.
#[must_use]
pub fn daily_bucket_start(unix_seconds: i64) -> i64 {
    unix_seconds.div_euclid(DAILY_BUCKET_SECONDS) * DAILY_BUCKET_SECONDS
}

/// Builds a group key from a source timestamp and partition value.
#[must_use]
pub fn group_key(unix_seconds: i64, partition: String) -> GroupKey {
    GroupKey {
        bucket_seconds: daily_bucket_start(unix_seconds),
        partition,
        second_partition: None,
    }
}

/// Computes the bounded set of groups affected by source row changes.
///
/// A group is retained even when its net count delta is zero, because an update
/// can change an aggregate value without changing that group's row count.
///
/// # Errors
/// Returns `InvalidOrOverLimit` for an invalid payload, arithmetic overflow, or
/// when the group-count or accounted-byte bound is exceeded.
pub fn affected_groups<T>(
    changes: impl IntoIterator<Item = GroupChange<T>>,
    mut group_for: impl FnMut(T) -> Option<GroupKey>,
) -> Result<AffectedGroups, AffectedGroupError> {
    let mut groups = AffectedGroups::default();
    for change in changes {
        for (image, delta) in [(change.before, -1), (change.after, 1)] {
            if let Some(image) = image {
                let group = group_for(image).ok_or(AffectedGroupError::InvalidOrOverLimit)?;
                add_group_delta(&mut groups, group, delta)?;
            }
        }
    }
    Ok(groups)
}

/// Selects integer aggregates supported by the bounded refresh path.
///
/// The engine supplies source field metadata. The policy parses the stored
/// SQL expressions and recognizes supported aggregate forms.
#[must_use]
pub fn supported_aggregates<'a>(
    stored: impl ExactSizeIterator<Item = StoredAggregate<'a>>,
    fields: &(impl Clone + Iterator<Item = AggregateField<'a>>),
) -> Option<Vec<AggregateSpec>> {
    let mut aggregates = Vec::with_capacity(stored.len());
    let mut has_count = false;
    for aggregate in stored {
        let Expr::Function(function) =
            cassie_sql::parser::parse_expression(aggregate.expression).ok()?
        else {
            return None;
        };
        if function.quantifier != AggregateQuantifier::Default
            || function.filter.is_some()
            || !function.order_by.is_empty()
        {
            return None;
        }
        let kind = if function.name.eq_ignore_ascii_case("count")
            && matches!(function.args.as_slice(), [Expr::Column(column)] if column == "*")
        {
            has_count = true;
            AggregateKind::Count
        } else {
            let [Expr::Column(column)] = function.args.as_slice() else {
                return None;
            };
            let field = fields
                .clone()
                .find(|field| ColumnIdentifierPath::reference_matches_stored(column, field.name))?;
            if !field.is_supported_integer {
                return None;
            }
            if function.name.eq_ignore_ascii_case("sum") {
                AggregateKind::Sum(field.name.to_owned())
            } else if function.name.eq_ignore_ascii_case("min") {
                AggregateKind::Min(field.name.to_owned())
            } else if function.name.eq_ignore_ascii_case("max") {
                AggregateKind::Max(field.name.to_owned())
            } else {
                return None;
            }
        };
        aggregates.push(AggregateSpec {
            alias: aggregate.alias.to_owned(),
            kind,
        });
    }
    has_count.then_some(aggregates)
}

/// The columns that the stored aggregate expressions take, where an expression
/// is a function of one column. Other expressions are never refreshed
/// incrementally.
#[must_use]
pub fn aggregate_columns<'a>(expressions: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    expressions
        .into_iter()
        .filter_map(|expression| {
            let Expr::Function(function) = cassie_sql::parser::parse_expression(expression).ok()?
            else {
                return None;
            };
            match function.args.as_slice() {
                [Expr::Column(column)] if column != "*" => Some(column.clone()),
                _ => None,
            }
        })
        .collect()
}

fn add_group_delta(
    groups: &mut AffectedGroups,
    group: GroupKey,
    delta: i64,
) -> Result<(), AffectedGroupError> {
    if !groups.deltas.contains_key(&group) {
        let group_count = groups
            .deltas
            .len()
            .checked_add(1)
            .ok_or(AffectedGroupError::InvalidOrOverLimit)?;
        if group_count > MAX_AFFECTED_GROUPS {
            return Err(AffectedGroupError::InvalidOrOverLimit);
        }
        let added_bytes = size_of::<GroupKey>()
            .checked_add(group.partition.capacity())
            .and_then(|bytes| {
                bytes.checked_add(group.second_partition.as_ref().map_or(0, String::capacity))
            })
            .and_then(|bytes| bytes.checked_add(size_of::<i64>()))
            .and_then(|bytes| bytes.checked_add(3 * size_of::<usize>()))
            .ok_or(AffectedGroupError::InvalidOrOverLimit)?;
        groups.retained_bytes = groups
            .retained_bytes
            .checked_add(added_bytes)
            .ok_or(AffectedGroupError::InvalidOrOverLimit)?;
        if groups.retained_bytes > MAX_AFFECTED_GROUP_BYTES {
            return Err(AffectedGroupError::InvalidOrOverLimit);
        }
    }
    let count = groups.deltas.entry(group).or_default();
    *count = count
        .checked_add(delta)
        .ok_or(AffectedGroupError::InvalidOrOverLimit)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        affected_groups, fallback_reason, supported_aggregates, AggregateAccumulator,
        AggregateField, AggregateInput, AggregateKind, AggregateSpec, FallbackReason, GroupChange,
        GroupKey, RefreshCheck, StoredAggregate,
    };

    #[test]
    fn should_choose_report_limit_before_empty_report_fallback() {
        // Arrange
        let exceeded = RefreshCheck::ChangeReport {
            row_count: 0,
            exceeded_limit: true,
        };
        let unavailable = RefreshCheck::ChangeReport {
            row_count: 0,
            exceeded_limit: false,
        };

        // Act
        let exceeded_reason = fallback_reason(exceeded);
        let unavailable_reason = fallback_reason(unavailable);

        // Assert
        assert_eq!(exceeded_reason, Some(FallbackReason::ChangeReportLimit));
        assert_eq!(
            unavailable_reason,
            Some(FallbackReason::ChangeReportUnavailable)
        );
    }

    #[test]
    fn should_recompute_a_group_when_an_update_has_zero_net_count_delta() {
        // Arrange
        let group = GroupKey {
            bucket_seconds: 1_767_225_600,
            partition: "device-1".to_owned(),
            second_partition: None,
        };
        let changes = [GroupChange {
            before: Some(group.clone()),
            after: Some(group.clone()),
        }];

        // Act
        let groups = affected_groups(changes, Some).expect("one changed group");

        // Assert
        assert_eq!(groups.deltas().get(&group), Some(&0));
        assert!(!groups.is_empty());
    }

    #[test]
    fn should_stop_before_decoding_the_after_image_when_group_memory_is_exhausted() {
        // Arrange
        let overhead = std::mem::size_of::<GroupKey>()
            + std::mem::size_of::<i64>()
            + 3 * std::mem::size_of::<usize>();
        let capacity = super::MAX_AFFECTED_GROUP_BYTES - overhead;
        let change = |size| GroupChange {
            before: Some(size),
            after: None,
        };

        // Act
        let admitted = affected_groups([change(capacity)], |size| {
            Some(super::group_key(-1, String::with_capacity(size)))
        })
        .expect("the exact limit is admissible");
        let declined = affected_groups(
            [GroupChange {
                before: Some(capacity + 1),
                after: Some(0),
            }],
            |size| {
                assert_ne!(size, 0, "decoded an after image following a refusal");
                Some(super::group_key(-1, String::with_capacity(size)))
            },
        );

        // Assert
        assert_eq!(admitted.retained_bytes(), super::MAX_AFFECTED_GROUP_BYTES);
        assert_eq!(
            admitted
                .deltas()
                .keys()
                .next()
                .expect("one bucket")
                .bucket_seconds,
            -86_400
        );
        assert_eq!(declined, Err(super::AffectedGroupError::InvalidOrOverLimit));
    }

    #[test]
    fn should_select_supported_integer_aggregates_with_count() {
        // Arrange
        let stored = [
            StoredAggregate {
                expression: "count(*)",
                alias: "row_count",
            },
            StoredAggregate {
                expression: "sum(amount)",
                alias: "total_amount",
            },
        ];
        let fields = [AggregateField {
            name: "amount",
            is_supported_integer: true,
        }];

        // Act
        let aggregates = supported_aggregates(stored.into_iter(), &fields.into_iter());

        // Assert
        assert_eq!(
            aggregates,
            Some(vec![
                AggregateSpec {
                    alias: "row_count".to_owned(),
                    kind: AggregateKind::Count,
                },
                AggregateSpec {
                    alias: "total_amount".to_owned(),
                    kind: AggregateKind::Sum("amount".to_owned()),
                },
            ])
        );
    }

    #[test]
    fn should_preserve_null_semantics_for_count_plus_integer_aggregates() {
        // Arrange
        let aggregates = vec![
            AggregateSpec {
                alias: "row_count".to_owned(),
                kind: AggregateKind::Count,
            },
            AggregateSpec {
                alias: "total_amount".to_owned(),
                kind: AggregateKind::Sum("amount".to_owned()),
            },
            AggregateSpec {
                alias: "minimum_amount".to_owned(),
                kind: AggregateKind::Min("amount".to_owned()),
            },
            AggregateSpec {
                alias: "maximum_amount".to_owned(),
                kind: AggregateKind::Max("amount".to_owned()),
            },
        ];
        let mut values = AggregateAccumulator::new(&aggregates, 3);

        // Act
        values
            .observe(1, [AggregateInput::Integer(8)])
            .expect("sum input");
        values
            .observe(2, [AggregateInput::Integer(8)])
            .expect("min input");
        values
            .observe(3, [AggregateInput::Integer(8)])
            .expect("max input");
        values
            .observe(1, [AggregateInput::Integer(-3)])
            .expect("sum input");
        values
            .observe(2, [AggregateInput::Integer(-3)])
            .expect("min input");
        values
            .observe(3, [AggregateInput::Integer(-3)])
            .expect("max input");
        values
            .observe(1, [AggregateInput::Null])
            .expect("null sum input");
        values
            .observe(2, [AggregateInput::Null])
            .expect("null min input");
        values
            .observe(3, [AggregateInput::Null])
            .expect("null max input");
        let result = values.finish();

        // Assert
        assert_eq!(
            result.map(|value| value.value).collect::<Vec<_>>(),
            vec![Some(3), Some(5), Some(-3), Some(8)]
        );
    }

    #[test]
    fn should_report_sum_overflow_instead_of_wrapping() {
        // Arrange
        let aggregates = [AggregateSpec {
            alias: "total_amount".to_owned(),
            kind: AggregateKind::Sum("amount".to_owned()),
        }];
        let mut values = AggregateAccumulator::new(&aggregates, 2);

        // Act
        values
            .observe(0, [AggregateInput::Integer(i64::MAX)])
            .expect("first sum input");
        let result = values.observe(0, [AggregateInput::Integer(1)]);

        // Assert
        assert_eq!(result, Err(super::AggregateError::SumOverflow));
    }
}
