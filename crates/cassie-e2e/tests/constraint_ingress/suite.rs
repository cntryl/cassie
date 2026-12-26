use cassie::types::Value;
use serde_json::json;

use crate::support_constraint_ingress::Fixture;

#[path = "contracts/semantics.rs"]
mod contracts_semantics;

#[path = "contracts/errors.rs"]
mod contracts_errors;
