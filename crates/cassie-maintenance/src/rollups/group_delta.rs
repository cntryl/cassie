//! Aggregates of a rollup group, worked out from its stored row and the source
//! rows that changed since.

use super::incremental::{AggregateInput, AggregateKind, AggregateOutput, AggregateSpec};

/// What one side of the changes to a group holds for one source field.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Side {
    /// The number of non-null values.
    values: usize,
    sum: i128,
    /// The least and the most value, absent when no value is non-null.
    extremes: Option<(i64, i64)>,
}

impl Side {
    fn observe(&mut self, value: i64) {
        self.values += 1;
        // A change report holds far fewer rows than an i128 sum of i64 allows.
        self.sum = self.sum.saturating_add(i128::from(value));
        self.extremes = Some(self.extremes.map_or((value, value), |(least, most)| {
            (least.min(value), most.max(value))
        }));
    }
}

/// The values that left and joined one aggregate of a group.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AggregateChange {
    removed: Side,
    added: Side,
    undecided: bool,
}

impl AggregateChange {
    /// Records the value of a row before its change.
    pub fn remove(&mut self, input: AggregateInput) {
        self.observe(input, false);
    }

    /// Records the value of a row after its change.
    pub fn add(&mut self, input: AggregateInput) {
        self.observe(input, true);
    }

    fn observe(&mut self, input: AggregateInput, added: bool) {
        match input {
            AggregateInput::Null => {}
            AggregateInput::Integer(value) if added => self.added.observe(value),
            AggregateInput::Integer(value) => self.removed.observe(value),
            AggregateInput::NonInteger => self.undecided = true,
        }
    }

    /// The aggregate after the changes.
    fn apply(&self, kind: &AggregateKind, prior: GroupValue, nullable: bool) -> GroupValue {
        let removes = self.removed.extremes.is_some();
        let prior = match prior {
            _ if self.undecided => return GroupValue::Unknown,
            GroupValue::Unknown => return GroupValue::Unknown,
            GroupValue::Null if removes => return GroupValue::Unknown,
            GroupValue::Null => None,
            GroupValue::Integer(value) => Some(value),
        };
        match kind {
            AggregateKind::Count => GroupValue::Unknown,
            // The group may have lost its last value. An added value does not rule
            // that out, because a later change in the same report can remove it.
            AggregateKind::Sum(_) if nullable && self.added.values < self.removed.values => {
                GroupValue::Unknown
            }
            AggregateKind::Sum(_) if prior.is_none() && self.added.extremes.is_none() => {
                GroupValue::Null
            }
            AggregateKind::Sum(_) => i128::from(prior.unwrap_or_default())
                .checked_sub(self.removed.sum)
                .and_then(|sum| sum.checked_add(self.added.sum))
                .and_then(|sum| i64::try_from(sum).ok())
                .map_or(GroupValue::Unknown, GroupValue::Integer),
            AggregateKind::Min(_) => self.extreme(prior, |(least, _)| least, i64::min),
            AggregateKind::Max(_) => self.extreme(prior, |(_, most)| most, i64::max),
        }
    }

    fn extreme(
        &self,
        prior: Option<i64>,
        end: impl Fn((i64, i64)) -> i64,
        better: impl Fn(i64, i64) -> i64,
    ) -> GroupValue {
        let added = self.added.extremes.map(&end);
        let Some(prior) = prior else {
            return added.map_or(GroupValue::Null, GroupValue::Integer);
        };
        // A removed value at the end leaves the next one unknown.
        let leaves = |removed| better(removed, prior) == removed;
        if self.removed.extremes.map(&end).is_some_and(leaves) {
            return GroupValue::Unknown;
        }
        GroupValue::Integer(added.map_or(prior, |added| better(added, prior)))
    }
}

/// One integer aggregate of a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupValue {
    /// The value of the aggregate.
    Integer(i64),
    /// An aggregate over no non-null value.
    Null,
    /// A value that only the source rows can tell.
    Unknown,
}

/// Works out each aggregate of a group that holds `row_count` rows after its
/// changes, in definition order.
///
/// `stored` reads an aggregate of the group as of the previous generation, and
/// `nullable` tells whether a source field may hold NULL. `changes` holds one
/// entry per aggregate. The result is `None` when the changes and the stored
/// values do not decide every aggregate, and the source rows have to be read.
pub fn changed_aggregates(
    aggregates: &[AggregateSpec],
    changes: &[AggregateChange],
    row_count: i64,
    stored: impl Fn(&str) -> GroupValue,
    nullable: impl Fn(&str) -> bool,
) -> Option<Vec<AggregateOutput>> {
    if aggregates.len() != changes.len() {
        return None;
    }
    aggregates
        .iter()
        .zip(changes)
        .map(|(aggregate, change)| {
            let field = match &aggregate.kind {
                AggregateKind::Count => {
                    return Some(AggregateOutput {
                        alias: aggregate.alias.clone(),
                        value: Some(row_count),
                    });
                }
                AggregateKind::Sum(field)
                | AggregateKind::Min(field)
                | AggregateKind::Max(field) => field,
            };
            let value =
                match change.apply(&aggregate.kind, stored(&aggregate.alias), nullable(field)) {
                    GroupValue::Integer(value) => Some(value),
                    GroupValue::Null => None,
                    GroupValue::Unknown => return None,
                };
            Some(AggregateOutput {
                alias: aggregate.alias.clone(),
                value,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{AggregateChange, GroupValue};
    use crate::rollups::incremental::{AggregateInput, AggregateKind};

    fn change(removed: &[i64], added: &[i64]) -> AggregateChange {
        let mut change = AggregateChange::default();
        for value in removed {
            change.remove(AggregateInput::Integer(*value));
        }
        for value in added {
            change.add(AggregateInput::Integer(*value));
        }
        change
    }

    fn applied(
        kind: fn(String) -> AggregateKind,
        prior: GroupValue,
        change: AggregateChange,
        nullable: bool,
    ) -> GroupValue {
        change.apply(&kind("f".to_owned()), prior, nullable)
    }

    #[test]
    fn should_move_a_sum_by_the_values_that_changed() {
        // Arrange
        let prior = GroupValue::Integer(10);

        // Act
        let sums = [
            applied(AggregateKind::Sum, prior, change(&[], &[5, -2]), true),
            applied(AggregateKind::Sum, prior, change(&[4], &[1]), true),
            applied(AggregateKind::Sum, prior, change(&[4], &[]), false),
            applied(
                AggregateKind::Sum,
                GroupValue::Null,
                change(&[], &[7]),
                true,
            ),
            applied(AggregateKind::Sum, GroupValue::Null, change(&[], &[]), true),
        ];

        // Assert
        assert_eq!(
            sums,
            [
                GroupValue::Integer(13),
                GroupValue::Integer(7),
                GroupValue::Integer(6),
                GroupValue::Integer(7),
                GroupValue::Null
            ]
        );
    }

    #[test]
    fn should_leave_a_sum_to_the_source_when_the_changes_do_not_decide_it() {
        // Arrange
        let mut malformed = AggregateChange::default();
        malformed.add(AggregateInput::NonInteger);
        let top = GroupValue::Integer(i64::MAX);

        // Act
        let sums = [
            applied(
                AggregateKind::Sum,
                GroupValue::Integer(4),
                change(&[4], &[]),
                true,
            ),
            applied(
                AggregateKind::Sum,
                GroupValue::Null,
                change(&[4], &[1]),
                false,
            ),
            applied(
                AggregateKind::Sum,
                GroupValue::Unknown,
                change(&[], &[1]),
                false,
            ),
            applied(AggregateKind::Sum, GroupValue::Integer(4), malformed, false),
            applied(AggregateKind::Sum, top, change(&[], &[1]), false),
            // One row went from 10 to 5 and then to NULL.
            applied(
                AggregateKind::Sum,
                GroupValue::Integer(10),
                change(&[10, 5], &[5]),
                true,
            ),
        ];

        // Assert
        assert_eq!(sums, [GroupValue::Unknown; 6]);
    }

    #[test]
    fn should_move_an_extreme_only_when_the_stored_one_stays() {
        // Arrange
        let prior = GroupValue::Integer(10);

        // Act
        let least = [
            applied(AggregateKind::Min, prior, change(&[], &[12]), true),
            applied(AggregateKind::Min, prior, change(&[11], &[3]), true),
            applied(AggregateKind::Min, prior, change(&[10], &[3]), true),
            applied(
                AggregateKind::Min,
                GroupValue::Null,
                change(&[], &[3, 1]),
                true,
            ),
        ];
        let most = [
            applied(AggregateKind::Max, prior, change(&[], &[12]), true),
            applied(AggregateKind::Max, prior, change(&[9], &[3]), true),
            applied(AggregateKind::Max, prior, change(&[10], &[30]), true),
            applied(AggregateKind::Max, GroupValue::Null, change(&[], &[]), true),
        ];

        // Assert
        assert_eq!(
            least,
            [
                GroupValue::Integer(10),
                GroupValue::Integer(3),
                GroupValue::Unknown,
                GroupValue::Integer(1)
            ]
        );
        assert_eq!(
            most,
            [
                GroupValue::Integer(12),
                GroupValue::Integer(10),
                GroupValue::Unknown,
                GroupValue::Null
            ]
        );
    }
}
