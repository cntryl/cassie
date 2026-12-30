# cassie_test_support test placements

Generated from `inventory.json`. Selected destinations record the reviewed physical layout; other destinations are proposals. Execution status is recorded separately.

| Test | Current source | Selected destination | Registration | Ignored | Instances | Placement review |
| --- | --- | --- | --- | --- | ---: | --- |
| `teardown_tests::should_drop_sql_fixture_owners_before_removing_directory` | [tests/support/sql_fixture.rs:192](../../../crates/cassie-e2e/tests/support/sql_fixture.rs#L192) | `tests/support/sql_fixture.rs` | registered | no | 2 | selected |
| `teardown_tests::should_report_directory_cleanup_failure_on_normal_drop` | [tests/support/sql_fixture.rs:235](../../../crates/cassie-e2e/tests/support/sql_fixture.rs#L235) | `tests/support/sql_fixture.rs` | registered | no | 2 | selected |
| `teardown_tests::should_report_cleanup_error_without_replacing_an_existing_panic` | [tests/support/sql_fixture.rs:255](../../../crates/cassie-e2e/tests/support/sql_fixture.rs#L255) | `tests/support/sql_fixture.rs` | registered | no | 2 | selected |
| `teardown_tests::should_report_cleanup_error_during_unwind_without_a_subscriber` | [tests/support/sql_fixture.rs:283](../../../crates/cassie-e2e/tests/support/sql_fixture.rs#L283) | `tests/support/sql_fixture.rs` | registered | no | 2 | selected |
| `tests::should_separate_fixture_namespaces_for_users_sharing_a_temp_directory` | [tests/support/temp_dirs.rs:267](../../../crates/cassie-e2e/tests/support/temp_dirs.rs#L267) | `tests/support/temp_dirs.rs` | registered | no | 3 | selected |
| `tests::should_sweep_an_abandoned_run_with_a_duplicated_owner_handle` | [tests/support/temp_dirs.rs:284](../../../crates/cassie-e2e/tests/support/temp_dirs.rs#L284) | `tests/support/temp_dirs.rs` | registered | no | 3 | selected |
| `tests::should_report_the_marker_content_guard_from_the_sweep` | [tests/support/temp_dirs.rs:322](../../../crates/cassie-e2e/tests/support/temp_dirs.rs#L322) | `tests/support/temp_dirs.rs` | registered | no | 3 | selected |
| `tests::should_sweep_only_stale_owned_runs_without_a_live_lock` | [tests/support/temp_dirs.rs:350](../../../crates/cassie-e2e/tests/support/temp_dirs.rs#L350) | `tests/support/temp_dirs.rs` | registered | no | 3 | selected |
