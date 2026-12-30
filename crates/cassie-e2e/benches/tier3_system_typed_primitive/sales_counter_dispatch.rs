use serde::Deserialize;

#[derive(Deserialize)]
struct Dispatch {
    inputs: Option<Inputs>,
}

#[derive(Deserialize)]
struct Inputs {
    tier: String,
    profile: String,
    owner: Option<String>,
}

pub(super) fn selects<T: AsRef<[u8]>>(
    event: &str,
    workflow: &str,
    runner_profile: &str,
    required_owner: Option<&str>,
    payload: impl FnOnce() -> T,
) -> serde_json::Result<bool> {
    if (event, workflow, runner_profile) != ("workflow_dispatch", "Bench Tiers 1–3", "full") {
        return Ok(false);
    }
    let dispatch: Dispatch = serde_json::from_slice(payload().as_ref())?;
    Ok(dispatch.inputs.is_some_and(|inputs| {
        inputs.tier == "tier3"
            && inputs.profile == "full"
            && required_owner.is_none_or(|owner| inputs.owner.as_deref() == Some(owner))
    }))
}
