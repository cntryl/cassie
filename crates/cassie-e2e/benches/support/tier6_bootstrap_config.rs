use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;

// The environment parser has already rejected a configured blank password.
pub(super) fn resolve_config(config: CassieRuntimeConfig) -> CassieRuntimeConfig {
    if config.password.is_empty() {
        with_test_root_password(config)
    } else {
        config
    }
}
