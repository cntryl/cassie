use cassie_test_support::support_sql;

use cassie::types::Value;
use cassie_runtime::CassieError;

include!("sql_contextual_literals/contracts/errors.rs");

include!("sql_contextual_literals/contracts/semantics.rs");
