//! #2072. Sample attribution for isolated, warmed password logins.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Sample {
    Verification,
    Other,
    Unresolved,
}

impl Sample {
    pub(super) fn classify<'a>(symbols: impl Iterator<Item = &'a str>) -> Self {
        let mut has_symbol = false;
        let mut incomplete = false;
        let mut argon = false;
        let mut generation = false;
        for name in symbols {
            let name = name.trim_start_matches('<');
            if name.is_empty() || matches!(name, "Unknown" | "??") {
                incomplete = true;
                continue;
            }
            has_symbol = true;
            if name.starts_with("cassie_engine::app::auth::verify_password") {
                return Self::Verification;
            }
            generation |= name.starts_with("cassie_engine::app::auth::hash_password");
            argon |= name.starts_with("argon2::");
        }
        if argon && !generation {
            Self::Verification
        } else if !has_symbol || incomplete {
            Self::Unresolved
        } else {
            Self::Other
        }
    }
}

#[derive(Default, serde::Serialize)]
pub(super) struct LoginSamples {
    pub(super) verification: u64,
    pub(super) other: u64,
    pub(super) unresolved: u64,
}

impl LoginSamples {
    pub(super) fn record(&mut self, sample: Sample, count: u64) {
        match sample {
            Sample::Verification => self.verification += count,
            Sample::Other => self.other += count,
            Sample::Unresolved => self.unresolved += count,
        }
    }

    pub(super) fn total(&self) -> u64 {
        self.verification + self.other + self.unresolved
    }
}
