//! Direct catalog and system-information lookups tracked by #817.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;

#[path = "../relations/catalog_lookup.rs"]
mod catalog_lookup_cases;

#[path = "../sizes/catalog_lookup.rs"]
mod sizes_catalog_lookup;

#[path = "../system_information/catalog_lookup.rs"]
mod system_information_catalog_lookup;
