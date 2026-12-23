// Integration suite: composite types and ROW values (#828 increment 1).
// Subsystem files live under `composite_types/`; shared fixtures stay in `support/`.

use cassie_test_support::support_composite_types;
use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_type_metadata_contract;

#[path = "composite_types/ddl.rs"]
mod ddl;

#[path = "composite_types/alter.rs"]
mod alter;

#[path = "composite_types/row_types.rs"]
mod row_types;

#[path = "composite_types/values.rs"]
mod values;

#[path = "composite_types/arrays.rs"]
mod arrays;

#[path = "composite_types/array_wire.rs"]
mod array_wire;

#[path = "composite_types/array_parameters.rs"]
mod array_parameters;

#[path = "composite_types/records.rs"]
mod records;

#[path = "composite_types/catalogs.rs"]
mod catalogs;

#[path = "composite_types/persistence.rs"]
mod persistence;

#[path = "composite_types/wire.rs"]
mod wire;

#[path = "composite_types/field_carriers.rs"]
mod field_carriers;

#[path = "composite_types/upsert.rs"]
mod upsert;

#[path = "composite_types/transactions.rs"]
mod transactions;

#[path = "composite_types/whole_row_json.rs"]
mod whole_row_json;
#[path = "composite_types/whole_row_names.rs"]
mod whole_row_names;

#[path = "composite_types/ordering.rs"]
mod ordering;

#[path = "composite_types/dependencies.rs"]
mod dependencies;

#[path = "composite_types/view_dependents.rs"]
mod view_dependents;

#[path = "composite_types/field_typing.rs"]
mod field_typing;

#[path = "composite_types/definitions.rs"]
mod definitions;

#[path = "composite_types/json_conversion.rs"]
mod json_conversion;
