use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Idle,
    Commit,
    Rollback,
}

pub(super) const ACTIONS: [Action; 3] = [Action::Idle, Action::Commit, Action::Rollback];

pub(super) fn ordered_actions(cycle: usize) -> [Action; 3] {
    let mut order = ACTIONS;
    order.rotate_left(cycle % ACTIONS.len());
    order
}

#[cfg(test)]
mod tests {
    /// Refs #1871
    #[test]
    fn should_rotate_the_first_action_across_three_cycles() {
        use super::ordered_actions;
        use super::Action::{Commit, Idle, Rollback};

        // Arrange
        let cycles = [0, 1, 2];

        // Act
        let arms = cycles.map(ordered_actions);

        // Assert
        assert_eq!(
            arms,
            [
                [Idle, Commit, Rollback],
                [Commit, Rollback, Idle],
                [Rollback, Idle, Commit],
            ]
        );
    }
}
