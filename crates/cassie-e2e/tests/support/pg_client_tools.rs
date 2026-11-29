//! Locates the PostgreSQL 18 client utilities (`psql`, `pg_dump`, `pg_restore`).
//!
//! Lookup order: the `CASSIE_<TOOL>_BIN` override, the known PostgreSQL 18 install
//! directories, then `PATH`. A missing tool fails the calling test; it never skips it.

use std::path::{Path, PathBuf};

const KNOWN_INSTALL_DIRS: [&str; 4] = [
    "/opt/homebrew/opt/postgresql@18/bin",
    "/usr/local/opt/postgresql@18/bin",
    "/usr/lib/postgresql/18/bin",
    "/usr/pgsql-18/bin",
];

fn candidates(tool: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let override_name = format!("CASSIE_{}_BIN", tool.to_ascii_uppercase());
    if let Some(value) = std::env::var_os(&override_name) {
        found.push(PathBuf::from(value));
    }
    found.extend(
        KNOWN_INSTALL_DIRS
            .iter()
            .map(|dir| Path::new(dir).join(tool)),
    );
    if let Some(path) = std::env::var_os("PATH") {
        found.extend(std::env::split_paths(&path).map(|dir| dir.join(tool)));
    }
    found
}

/// Returns the path of the requested PostgreSQL client tool, panicking with install
/// guidance when it cannot be found.
pub fn locate_pg_client_tool(tool: &str) -> String {
    let searched = candidates(tool);
    let Some(found) = searched.iter().find(|path| path.is_file()) else {
        panic!(
            "PostgreSQL 18 client tool `{tool}` was not found. Install the PostgreSQL 18 \
             client utilities (macOS: `brew install postgresql@18`; Debian/Ubuntu: \
             `postgresql-client-18` from the PGDG apt repository) or set \
             CASSIE_{}_BIN. Searched: {searched:?}",
            tool.to_ascii_uppercase()
        );
    };
    found.to_string_lossy().into_owned()
}
