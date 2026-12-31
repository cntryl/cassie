#[derive(serde::Deserialize)]
struct Dispatch {
    inputs: Option<Inputs>,
}

#[derive(serde::Deserialize)]
struct Inputs {
    tier: String,
    profile: String,
    owner: Option<String>,
}

pub(super) fn selects<T: AsRef<[u8]>>(
    event: &str,
    workflow: &str,
    runner_profile: &str,
    payload: impl FnOnce() -> T,
) -> serde_json::Result<bool> {
    if (event, workflow, runner_profile) != ("workflow_dispatch", "Bench Tiers 1–3", "full") {
        return Ok(false);
    }
    let dispatch: Dispatch = serde_json::from_slice(payload().as_ref())?;
    Ok(dispatch.inputs.is_some_and(|inputs| {
        inputs.tier == "tier3"
            && inputs.profile == "full"
            && inputs.owner.as_deref() == Some("tier3_system_graph")
    }))
}

pub(super) fn pair_order(pair: usize) -> [usize; 2] {
    if pair.is_multiple_of(2) {
        [0, 1]
    } else {
        [1, 0]
    }
}

#[cfg(test)]
mod tests {
    /// Refs #1355
    #[test]
    fn should_select_the_explicit_full_tier3_graph_dispatch() {
        use super::selects;

        const NAMED: &str =
            r#"{"inputs":{"tier":"tier3","profile":"full","owner":"tier3_system_graph"}}"#;

        // Arrange
        let outcomes = [
            (r#"{"inputs":{"tier":"tier3","profile":"full"}}"#, false),
            (
                r#"{"inputs":{"tier":"tier3","profile":"full","owner":""}}"#,
                false,
            ),
            (
                r#"{"inputs":{"tier":"tier3","profile":"full","owner":"tier3_system_query"}}"#,
                false,
            ),
            (
                r#"{"inputs":{"tier":"all","profile":"full","owner":"tier3_system_graph"}}"#,
                false,
            ),
            (
                r#"{"inputs":{"tier":"tier3","profile":"smoke","owner":"tier3_system_graph"}}"#,
                false,
            ),
            (NAMED, true),
        ];

        // Act
        let selected = outcomes.map(|(payload, _)| {
            selects("workflow_dispatch", "Bench Tiers 1–3", "full", || payload).unwrap()
        });

        // Assert
        assert_eq!(selected, outcomes.map(|(_, expected)| expected));
    }

    /// Refs #1355
    #[test]
    fn should_skip_runs_outside_the_manual_full_tiers_route() {
        use super::selects;

        // Arrange
        let contexts = [
            ("schedule", "Bench Tiers 1–3", "full"),
            ("workflow_dispatch", "Bench Product", "full"),
            ("workflow_dispatch", "Bench Tiers 1–3", "standard"),
        ];
        let payload =
            || -> &'static str { panic!("an excluded run must not read the dispatch payload") };

        // Act
        let selected = contexts
            .map(|(event, workflow, profile)| selects(event, workflow, profile, payload).unwrap());

        // Assert
        assert_eq!(selected, [false; 3]);
    }

    /// Refs #1355
    #[test]
    fn should_alternate_arm_placement_in_each_measured_pair() {
        // Arrange
        let measured_pairs = [0, 1, 2, 3];

        // Act
        let order = measured_pairs.map(super::pair_order);

        // Assert
        assert_eq!(order, [[0, 1], [1, 0], [0, 1], [1, 0]]);
    }
}
