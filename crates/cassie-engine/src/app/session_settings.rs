use std::collections::BTreeMap;

use serde::Serialize;

use cassie_runtime::CassieError;

#[path = "session_settings/compat.rs"]
mod compat;
pub(crate) use compat::milliseconds as parse_milliseconds_setting;
#[path = "session_settings/temporal.rs"]
mod temporal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SettingKind {
    Mutable,
    Fixed,
}

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct SettingSpec {
    pub name: &'static str,
    pub default: &'static str,
    pub kind: SettingKind,
}

pub(crate) const SETTINGS: &[SettingSpec] = &[
    SettingSpec {
        name: "application_name",
        default: "",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "bytea_output",
        default: "hex",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "check_function_bodies",
        default: "on",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "client_encoding",
        default: "UTF8",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "client_min_messages",
        default: "notice",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "datestyle",
        default: "ISO, MDY",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "default_table_access_method",
        default: "heap",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "default_tablespace",
        default: "",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "default_transaction_isolation",
        default: "read committed",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "default_transaction_read_only",
        default: "off",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "default_transaction_deferrable",
        default: "off",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "extra_float_digits",
        default: "3",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "hnsw.ef_search",
        default: "40",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "idle_in_transaction_session_timeout",
        default: "0",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "idle_session_timeout",
        default: "0",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "integer_datetimes",
        default: "on",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "intervalstyle",
        default: "postgres",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "ivfflat.probes",
        default: "1",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "jit",
        default: "off",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "lock_timeout",
        default: "0",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "max_index_keys",
        default: "32",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "max_identifier_length",
        default: "63",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "synchronize_seqscans",
        default: "on",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "row_security",
        default: "on",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "search_path",
        default: "public",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "server_encoding",
        default: "UTF8",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "server_version",
        default: "16.0",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "server_version_num",
        default: "160000",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "standard_conforming_strings",
        default: "on",
        kind: SettingKind::Fixed,
    },
    SettingSpec {
        name: "statement_timeout",
        default: "0",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "timezone",
        default: "UTC",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "timezone_abbreviations",
        default: "Default",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "transaction_timeout",
        default: "0",
        kind: SettingKind::Mutable,
    },
    SettingSpec {
        name: "xmloption",
        default: "content",
        kind: SettingKind::Mutable,
    },
];

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct SessionSettings {
    mutable: BTreeMap<String, String>,
    startup: BTreeMap<String, String>,
}

impl SessionSettings {
    pub(crate) fn get(&self, name: &str) -> Result<String, CassieError> {
        Ok(self.get_ref(name)?.to_owned())
    }

    pub(crate) fn get_ref(&self, name: &str) -> Result<&str, CassieError> {
        let spec = find(name)?;
        Ok(self
            .mutable
            .get(spec.name)
            .map_or(spec.default, String::as_str))
    }

    pub(crate) fn set_startup(&mut self, name: &str, value: &str) -> Result<(), CassieError> {
        let canonical = self.set(name, value)?;
        self.startup.insert(find(name)?.name.to_string(), canonical);
        Ok(())
    }

    pub(crate) fn reset(&mut self, name: &str) -> Result<String, CassieError> {
        let spec = find(name)?;
        if let Some(value) = self.startup.get(spec.name) {
            self.mutable.insert(spec.name.to_string(), value.clone());
            return Ok(value.clone());
        }
        self.mutable.remove(spec.name);
        Ok(spec.default.to_string())
    }

    /// The number that was set for `name`, or `None` when it has its default.
    pub(crate) fn chosen_number(&self, name: &str) -> Option<usize> {
        self.mutable.get(name)?.parse().ok()
    }

    /// Restores one setting's value from an earlier snapshot.
    pub(crate) fn restore_from(&mut self, name: &str, snapshot: &Self) {
        let Ok(spec) = find(name) else {
            return;
        };
        match snapshot.mutable.get(spec.name) {
            Some(value) => {
                self.mutable.insert(spec.name.to_string(), value.clone());
            }
            None => {
                self.mutable.remove(spec.name);
            }
        }
    }

    /// The setting's canonical name and stored (non-default) value.
    pub(crate) fn stored_entry(&self, name: &str) -> Option<(&'static str, Option<String>)> {
        let spec = find(name).ok()?;
        Some((spec.name, self.mutable.get(spec.name).cloned()))
    }

    /// Ends `SET LOCAL` for one setting: a session-level write made in the
    /// transaction wins, otherwise the BEGIN-time value returns.
    pub(crate) fn restore_local(
        &mut self,
        name: &str,
        snapshot: &Self,
        writes: &BTreeMap<String, Option<String>>,
    ) {
        let Ok(spec) = find(name) else {
            return;
        };
        match writes.get(spec.name) {
            Some(Some(value)) => {
                self.mutable.insert(spec.name.to_string(), value.clone());
            }
            Some(None) => {
                self.mutable.remove(spec.name);
            }
            None => self.restore_from(name, snapshot),
        }
    }

    pub(crate) fn reset_all(&mut self) {
        self.mutable.clone_from(&self.startup);
    }

    pub(crate) fn set(&mut self, name: &str, value: &str) -> Result<String, CassieError> {
        let spec = find(name)?;
        let current = self
            .mutable
            .get(spec.name)
            .map_or(spec.default, String::as_str);
        let canonical = match temporal::canonical(spec.name, value, current)
            .or_else(|| compat::canonical(spec.name, value))
        {
            Some(canonical) => canonical?,
            None => validate_value(spec, value)?,
        };
        if spec.kind == SettingKind::Mutable {
            self.mutable
                .insert(spec.name.to_string(), canonical.clone());
        }
        Ok(canonical)
    }
}

#[must_use]
pub fn all() -> &'static [SettingSpec] {
    SETTINGS
}

fn find(name: &str) -> Result<&'static SettingSpec, CassieError> {
    SETTINGS
        .iter()
        .find(|spec| spec.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| {
            CassieError::InvalidParameterValue(format!(
                "unrecognized configuration parameter \"{name}\""
            ))
        })
}

fn validate_value(spec: &SettingSpec, value: &str) -> Result<String, CassieError> {
    let trimmed = value.trim();
    let valid = match spec.name {
        "application_name" | "search_path" => true,
        "default_transaction_read_only" | "default_transaction_deferrable" => {
            parse_bool(trimmed).is_ok()
        }
        "client_min_messages" => matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "debug5"
                | "debug4"
                | "debug3"
                | "debug2"
                | "debug1"
                | "log"
                | "notice"
                | "warning"
                | "error"
        ),
        "server_encoding" => {
            matches!(trimmed.to_ascii_lowercase().as_str(), "utf8" | "utf-8")
        }
        _ => trimmed.eq_ignore_ascii_case(spec.default),
    };
    if !valid {
        return Err(CassieError::InvalidParameterValue(format!(
            "invalid value for parameter \"{}\": \"{trimmed}\"",
            spec.name
        )));
    }
    Ok(match spec.name {
        "server_encoding" => "UTF8".to_string(),
        "client_min_messages" => trimmed.to_ascii_lowercase(),
        "default_transaction_read_only" | "default_transaction_deferrable" => {
            if parse_bool(trimmed)? { "on" } else { "off" }.to_string()
        }
        _ if spec.kind == SettingKind::Fixed => spec.default.to_string(),
        _ => trimmed.to_string(),
    })
}

pub(super) fn parse_bool(value: &str) -> Result<bool, CassieError> {
    crate::types::boolean::parse_text(value).ok_or_else(|| {
        CassieError::InvalidParameterValue(format!("invalid boolean value: {value}"))
    })
}
