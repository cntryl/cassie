//! Write-path decision logic for UPDATE, DELETE, MERGE, and TRUNCATE.

pub mod array_assignment;
pub mod equality;
pub mod referential_action;
pub mod returning_types;
pub mod truncate;
