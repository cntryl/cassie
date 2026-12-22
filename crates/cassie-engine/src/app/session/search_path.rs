//! The schema search path, kept apart from the text settings.

use super::{CassieSession, SessionStateSnapshot};
use crate::catalog::DEFAULT_SCHEMA;
use cassie_runtime::CassieError;

pub(super) const SEARCH_PATH: &str = "search_path";

impl CassieSession {
    #[must_use]
    pub fn search_path(&self) -> Vec<String> {
        let mut path = self.search_path.lock().clone();
        if path.is_empty() {
            path.push(DEFAULT_SCHEMA.to_string());
        }
        path
    }

    pub fn set_search_path(&self, path: Vec<String>) {
        let _ = self.set_search_path_for_operation(path);
    }

    pub(crate) fn set_search_path_for_operation(
        &self,
        path: Vec<String>,
    ) -> Result<(), CassieError> {
        self.apply_session_write(&[SEARCH_PATH], || {
            self.set_search_path_locked(path);
            Ok(())
        })
    }

    pub(super) fn set_search_path_locked(&self, path: Vec<String>) {
        let normalized = if path.is_empty() {
            vec![DEFAULT_SCHEMA.to_string()]
        } else {
            path
        };
        *self.search_path.lock() = normalized;
    }

    /// Ends `SET LOCAL search_path`: a session-level change made in the
    /// transaction wins, otherwise the BEGIN-time path returns.
    pub(super) fn restore_local_search_path(
        &self,
        begin: &SessionStateSnapshot,
        session_write: Option<Vec<String>>,
    ) {
        *self.search_path.lock() = session_write.unwrap_or_else(|| begin.search_path.clone());
    }
}

pub(super) fn parse_search_path(raw: &str) -> Vec<String> {
    let mut quoted = false;
    let mut start = 0;
    let mut path = Vec::new();
    for (position, character) in raw.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                push_search_path_entry(&mut path, &raw[start..position]);
                start = position + 1;
            }
            _ => {}
        }
    }
    push_search_path_entry(&mut path, &raw[start..]);
    if path.is_empty() {
        return vec![DEFAULT_SCHEMA.to_string()];
    }
    path
}

fn push_search_path_entry(path: &mut Vec<String>, entry: &str) {
    let entry = entry.trim();
    if entry.is_empty() {
        return;
    }
    path.push(
        entry
            .strip_prefix('"')
            .and_then(|name| name.strip_suffix('"'))
            .map_or_else(
                || entry.to_ascii_lowercase(),
                |name| name.replace("\"\"", "\""),
            ),
    );
}
