use super::{
    normalize_role_name, Arc, Argon2, Cassie, CassieSession, Mutex, PasswordHash, PasswordHasher,
    PasswordVerifier, RoleMeta,
};
use cassie_runtime::CassieError;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;

#[cfg(test)]
thread_local! {
    static PASSWORD_HASH_GENERATION_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
    static PASSWORD_VERIFICATION_COUNT: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

#[derive(Debug)]
pub(crate) struct AuthenticatedPrincipal {
    pub(crate) session: CassieSession,
    pub(crate) role: RoleMeta,
}

/// Authentication data safe to return to a network adapter.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct NetworkPrincipal {
    pub session: CassieSession,
    pub role: NetworkRole,
}

/// Public role facts required by network adapters, without credential material.
#[derive(Clone)]
#[doc(hidden)]
pub struct NetworkRole {
    pub name: String,
    is_admin: bool,
    database_grants: Option<BTreeSet<String>>,
    external_role: Option<Arc<super::ExternalRoleAuthority>>,
}

impl std::fmt::Debug for NetworkRole {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NetworkRole")
            .field("name", &self.name)
            .field("is_admin", &self.is_admin)
            .finish_non_exhaustive()
    }
}

impl NetworkRole {
    /// Reports whether this authenticated role snapshot is an administrator.
    #[must_use]
    #[doc(hidden)]
    pub const fn is_admin(&self) -> bool {
        self.is_admin
    }

    /// Reports whether this authenticated role snapshot grants database access.
    #[must_use]
    #[doc(hidden)]
    pub fn can_access_database(&self, database: &str) -> bool {
        if let Some(authority) = self.external_role.as_ref() {
            return authority.allows_database(database);
        }
        self.is_admin
            || self.database_grants.as_ref().is_some_and(|grants| {
                grants
                    .iter()
                    .any(|grant| grant.eq_ignore_ascii_case(database))
            })
    }
}

impl NetworkRole {
    pub(super) fn external(name: String, authority: Arc<super::ExternalRoleAuthority>) -> Self {
        Self {
            name,
            is_admin: false,
            database_grants: None,
            external_role: Some(authority),
        }
    }
}

impl From<AuthenticatedPrincipal> for NetworkPrincipal {
    fn from(principal: AuthenticatedPrincipal) -> Self {
        Self {
            session: principal.session,
            role: NetworkRole {
                name: principal.role.name,
                is_admin: principal.role.is_admin,
                database_grants: principal.role.database_grants,
                external_role: None,
            },
        }
    }
}

pub(super) fn hash_password(password: &str) -> Result<String, CassieError> {
    #[cfg(test)]
    PASSWORD_HASH_GENERATION_COUNT.with(|count| count.set(count.get().saturating_add(1)));
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| CassieError::Execution(format!("failed to hash role password: {error}")))
}

pub(super) fn verify_password(hash: &str, password: &str) -> Result<bool, CassieError> {
    #[cfg(test)]
    PASSWORD_VERIFICATION_COUNT.with(|count| count.set(count.get().saturating_add(1)));
    let parsed = PasswordHash::new(hash)
        .map_err(|error| CassieError::Execution(format!("invalid password hash: {error}")))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

fn password_candidate(password: Option<&str>) -> Cow<'_, str> {
    match password.filter(|candidate| !candidate.is_empty()) {
        Some(candidate) => Cow::Borrowed(candidate),
        None => Cow::Owned(uuid::Uuid::new_v4().to_string()),
    }
}

#[derive(Default)]
struct LazyPasswordHashState {
    hash: OnceLock<String>,
    initialization: Mutex<()>,
}

#[derive(Clone, Default)]
pub(crate) struct LazyPasswordHash(Arc<LazyPasswordHashState>);

impl LazyPasswordHash {
    fn get_or_initialize(&self, password: impl FnOnce() -> String) -> Result<&str, CassieError> {
        if let Some(hash) = self.0.hash.get() {
            return Ok(hash);
        }

        let _initialization = self.0.initialization.lock();
        if self.0.hash.get().is_none() {
            let generated = hash_password(&password())?;
            let _ = self.0.hash.set(generated);
        }
        self.0.hash.get().map(String::as_str).ok_or_else(|| {
            CassieError::Execution("failed to initialize authentication password hash".to_string())
        })
    }

    fn remember(&self, hash: &str) {
        if self.0.hash.get().is_some() {
            return;
        }

        let _initialization = self.0.initialization.lock();
        if self.0.hash.get().is_none() {
            let _ = self.0.hash.set(hash.to_owned());
        }
    }
}

struct PreparedAuthenticationHashes<'a> {
    bootstrap: Option<&'a str>,
    dummy: &'a str,
}

impl Cassie {
    #[must_use]
    #[doc(hidden)]
    pub fn authentication_enabled(&self) -> bool {
        !self.auth_password.is_empty()
    }

    #[doc(hidden)]
    pub fn validate_network_listener(&self, listener: SocketAddr) -> Result<(), CassieError> {
        crate::config::validate_listener_password(&self.auth_password, listener)?;

        let bootstrap_role = normalize_role_name(&self.auth_user);
        if self.lookup_role(&bootstrap_role)?.is_some_and(|role| {
            role.password_hash
                .as_deref()
                .is_none_or(|hash| hash.trim().is_empty())
        }) {
            return Err(
                crate::config::CassieRuntimeConfigError::PasswordlessBootstrapRole {
                    role: bootstrap_role,
                    listener: listener.to_string(),
                }
                .into(),
            );
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn validate_rest_network_listener(&self, listener: SocketAddr) -> Result<(), CassieError> {
        self.validate_network_listener(listener)?;
        crate::config::validate_rest_listener_transport(
            self.rest_tls_cert_file.as_deref(),
            self.rest_tls_key_file.as_deref(),
            self.rest_tls_cert_pem.as_deref(),
            self.rest_tls_key_pem.as_deref(),
            self.rest_tls_acm_cert_arn.as_deref(),
            self.allow_insecure_non_loopback_listen || self.rest_external_https,
            listener,
        )?;
        Ok(())
    }

    pub(crate) fn authenticate_principal(
        &self,
        user: &str,
        password: Option<&str>,
        database: Option<String>,
    ) -> Result<AuthenticatedPrincipal, CassieError> {
        self.authenticate_principal_inner(user, password, database, true)
    }

    fn authenticate_principal_inner(
        &self,
        user: &str,
        password: Option<&str>,
        database: Option<String>,
        allow_passwordless: bool,
    ) -> Result<AuthenticatedPrincipal, CassieError> {
        let hashes = self.prepare_authentication_hashes()?;
        let normalized = normalize_role_name(user);
        if normalized.is_empty() {
            let candidate = password_candidate(password);
            let _ = verify_password(hashes.dummy, &candidate);
            return Err(CassieError::Unauthorized);
        }

        if let Some(role) = self.find_login_role(&normalized)? {
            Self::validate_role_credentials(&role, password, allow_passwordless, hashes.dummy)?;
            let database = database.unwrap_or_else(|| self.default_database.clone());
            self.ensure_database_exists(&database)?;
            if !role.can_access_database(&database) {
                return Err(CassieError::InsufficientPrivilege);
            }
            let session =
                CassieSession::authenticated(role.name.clone(), Some(database), role.is_admin)
                    .bound_to_role(&role);
            return Ok(AuthenticatedPrincipal { session, role });
        }

        self.authenticate_bootstrap_admin(
            &normalized,
            password,
            database,
            allow_passwordless,
            &hashes,
        )
    }

    /// # Errors
    /// Returns an error if credentials, database access, or rate-limit admission fail.
    pub fn authenticate_network_principal(
        &self,
        user: &str,
        password: Option<&str>,
        database: Option<String>,
        peer_ip: IpAddr,
    ) -> Result<NetworkPrincipal, CassieError> {
        self.authenticate_network_principal_full(user, password, database, peer_ip)
            .map(NetworkPrincipal::from)
    }

    pub(crate) fn authenticate_network_principal_full(
        &self,
        user: &str,
        password: Option<&str>,
        database: Option<String>,
        peer_ip: IpAddr,
    ) -> Result<AuthenticatedPrincipal, CassieError> {
        let attempt = self.auth_rate_limiter.consume(user, peer_ip)?;
        let result = self.authenticate_principal_inner(user, password, database, false);
        if result.is_ok() {
            self.auth_rate_limiter.refund(&attempt);
        }
        result
    }

    fn authenticate_bootstrap_admin(
        &self,
        normalized_user: &str,
        password: Option<&str>,
        database: Option<String>,
        allow_passwordless: bool,
        hashes: &PreparedAuthenticationHashes<'_>,
    ) -> Result<AuthenticatedPrincipal, CassieError> {
        let bootstrap_user = normalize_role_name(&self.auth_user);
        if !normalized_user.eq_ignore_ascii_case(&bootstrap_user) {
            let candidate = password_candidate(password);
            let _ = verify_password(hashes.dummy, &candidate);
            return Err(CassieError::Unauthorized);
        }

        if self.auth_password.is_empty() {
            let candidate = password_candidate(password);
            let _ = verify_password(hashes.dummy, &candidate);
            if !allow_passwordless || password.is_some_and(|value| !value.is_empty()) {
                return Err(CassieError::Unauthorized);
            }
        } else {
            let candidate = password_candidate(password);
            let verified = hashes.bootstrap.map_or_else(
                || {
                    let _ = verify_password(hashes.dummy, &candidate);
                    false
                },
                |hash| verify_password(hash, &candidate).unwrap_or(false),
            );
            if !verified {
                return Err(CassieError::Unauthorized);
            }
        }

        let role = RoleMeta::bootstrap_admin(&self.auth_user, None);
        let database = database.unwrap_or_else(|| self.default_database.clone());
        self.ensure_database_exists(&database)?;
        let session = CassieSession::authenticated(role.name.clone(), Some(database), true);
        Ok(AuthenticatedPrincipal { session, role })
    }

    fn validate_role_credentials(
        role: &RoleMeta,
        password: Option<&str>,
        allow_passwordless: bool,
        dummy_password_hash: &str,
    ) -> Result<(), CassieError> {
        let supplied_password = password.filter(|candidate| !candidate.is_empty());
        let candidate = password_candidate(password);
        let hash = role
            .can_login
            .then_some(role.password_hash.as_deref())
            .flatten()
            .unwrap_or(dummy_password_hash);
        let verified = verify_password(hash, &candidate).unwrap_or(false);
        let passwordless_allowed = allow_passwordless
            && !role.aws_iam_login
            && role.can_login
            && role.password_hash.is_none()
            && password.is_none_or(str::is_empty);
        if !passwordless_allowed
            && (role.aws_iam_login
                || !role.can_login
                || role.password_hash.is_none()
                || supplied_password.is_none()
                || !verified)
        {
            return Err(CassieError::Unauthorized);
        }

        Ok(())
    }

    pub(crate) fn initialize_bootstrap_password_hash(&self) -> Result<Option<&str>, CassieError> {
        if self.auth_password.is_empty() {
            return Ok(None);
        }
        self.bootstrap_password_hash
            .get_or_initialize(|| self.auth_password.clone())
            .map(Some)
    }

    pub(super) fn remember_bootstrap_password_hash(&self, hash: &str) {
        self.bootstrap_password_hash.remember(hash);
    }

    fn prepare_authentication_hashes(
        &self,
    ) -> Result<PreparedAuthenticationHashes<'_>, CassieError> {
        let dummy = self
            .dummy_password_hash
            .get_or_initialize(|| uuid::Uuid::new_v4().to_string())?;
        let bootstrap = self.initialize_bootstrap_password_hash()?;
        Ok(PreparedAuthenticationHashes { bootstrap, dummy })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_password() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn password_hash_generation_count() -> usize {
        PASSWORD_HASH_GENERATION_COUNT.with(std::cell::Cell::get)
    }

    fn reset_password_hash_generation_count() {
        PASSWORD_HASH_GENERATION_COUNT.with(|count| count.set(0));
    }

    fn test_path(label: &str) -> String {
        std::env::temp_dir()
            .join(format!("cassie-auth-{label}-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned()
    }

    fn cassie_with_config(
        label: &str,
        config: crate::config::CassieRuntimeConfig,
    ) -> (Cassie, String) {
        let path = std::env::temp_dir()
            .join(format!(
                "cassie-rest-listener-{label}-{}",
                uuid::Uuid::new_v4()
            ))
            .to_string_lossy()
            .to_string();
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("cassie");
        cassie.startup().expect("startup");
        (cassie, path)
    }

    #[test]
    fn should_require_rest_tls_for_actual_non_loopback_listener() {
        // Arrange
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password,
            ..crate::config::CassieRuntimeConfig::default()
        };
        let (cassie, path) = cassie_with_config("requires-tls", config);
        let listener = "0.0.0.0:0".parse().expect("listener address");

        // Act
        let error = cassie
            .validate_rest_network_listener(listener)
            .expect_err("non-loopback REST listener should require TLS");

        // Assert
        assert!(error.to_string().contains("REST TLS is required"));
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn should_return_credential_free_network_principal() {
        // Arrange
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password: password.clone(),
            ..crate::config::CassieRuntimeConfig::default()
        };
        let (cassie, path) = cassie_with_config("network-principal", config);

        // Act
        let principal = cassie
            .authenticate_network_principal(
                "root",
                Some(&password),
                None,
                "127.0.0.1".parse().expect("peer address"),
            )
            .expect("authenticate network principal");

        // Assert
        assert_eq!(principal.role.name, "root");
        assert!(principal.role.is_admin);
        assert_eq!(principal.session.user, "root");
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn should_preserve_authenticated_database_grant_snapshot() {
        // Arrange
        let mut role = RoleMeta::new("reader", true, false, None);
        role.grant_database("Orders");
        let authenticated = AuthenticatedPrincipal {
            session: CassieSession::authenticated("reader".to_string(), None, false),
            role: role.clone(),
        };

        // Act
        let principal = NetworkPrincipal::from(authenticated);
        role.revoke_database("orders");

        // Assert
        assert!(principal.role.can_access_database("orders"));
        assert!(!principal.role.can_access_database("inventory"));
        assert!(!role.can_access_database("orders"));
    }

    #[test]
    fn should_allow_password_authenticated_loopback_rest_listener_without_tls() {
        // Arrange
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password,
            ..crate::config::CassieRuntimeConfig::default()
        };
        let (cassie, path) = cassie_with_config("loopback", config);
        let listener = "127.0.0.1:0".parse().expect("listener address");

        // Act
        let validation = cassie.validate_rest_network_listener(listener);

        // Assert
        assert!(validation.is_ok());
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn should_preserve_explicit_insecure_non_loopback_rest_listener_override() {
        // Arrange
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password,
            allow_insecure_non_loopback_listen: true,
            ..crate::config::CassieRuntimeConfig::default()
        };
        let (cassie, path) = cassie_with_config("insecure-override", config);
        let listener = "0.0.0.0:0".parse().expect("listener address");

        // Act
        let validation = cassie.validate_rest_network_listener(listener);

        // Assert
        assert!(validation.is_ok());
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn should_defer_authentication_hashes_for_embedded_construction() {
        // Arrange
        let path = test_path("deferred-hashes");
        reset_password_hash_generation_count();

        // Act
        let cassie = Cassie::new_with_data_dir(&path).expect("embedded Cassie");
        let generated_hashes = password_hash_generation_count();
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);

        // Assert
        assert_eq!(generated_hashes, 0);
    }

    #[test]
    fn should_hash_fresh_bootstrap_credentials_once_during_startup() {
        // Arrange
        let path = test_path("startup-hash");
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password,
            ..crate::config::CassieRuntimeConfig::default()
        };
        reset_password_hash_generation_count();

        // Act
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("Cassie");
        cassie.startup().expect("startup");
        let generated_hashes = password_hash_generation_count();
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);

        // Assert
        assert_eq!(generated_hashes, 1);
    }

    #[test]
    fn should_reuse_persisted_bootstrap_hash_during_restart_authentication() {
        // Arrange
        let path = test_path("restart-hash");
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password: password.clone(),
            ..crate::config::CassieRuntimeConfig::default()
        };
        let initial =
            Cassie::new_with_data_dir_and_config(&path, config.clone()).expect("initial Cassie");
        initial.startup().expect("initial startup");
        drop(initial);
        reset_password_hash_generation_count();

        // Act
        let restarted =
            Cassie::new_with_data_dir_and_config(&path, config).expect("restarted Cassie");
        restarted.startup().expect("restart");
        let generated_during_restart = password_hash_generation_count();
        let authentication = restarted.authenticate_principal("root", Some(&password), None);
        let generated_after_authentication = password_hash_generation_count();
        drop(restarted);
        let _ = std::fs::remove_dir_all(path);

        // Assert
        assert!(authentication.is_ok());
        assert_eq!(generated_during_restart, 0);
        assert_eq!(generated_after_authentication, 1);
    }

    #[test]
    fn should_hash_rotated_bootstrap_credentials_once_during_restart() {
        // Arrange
        let path = test_path("rotated-hash");
        let old_password = fixture_password();
        let new_password = fixture_password();
        let initial = Cassie::new_with_data_dir_and_config(
            &path,
            crate::config::CassieRuntimeConfig {
                password: old_password.clone(),
                ..crate::config::CassieRuntimeConfig::default()
            },
        )
        .expect("initial Cassie");
        initial.startup().expect("initial startup");
        drop(initial);
        reset_password_hash_generation_count();

        // Act
        let restarted = Cassie::new_with_data_dir_and_config(
            &path,
            crate::config::CassieRuntimeConfig {
                password: new_password.clone(),
                ..crate::config::CassieRuntimeConfig::default()
            },
        )
        .expect("restarted Cassie");
        restarted.startup().expect("rotated startup");
        let generated_during_restart = password_hash_generation_count();
        let old_authentication =
            restarted.authenticate_principal("root", Some(&old_password), None);
        let new_authentication =
            restarted.authenticate_principal("root", Some(&new_password), None);
        let generated_after_authentication = password_hash_generation_count();
        drop(restarted);
        let _ = std::fs::remove_dir_all(path);

        // Assert
        assert!(matches!(old_authentication, Err(CassieError::Unauthorized)));
        assert!(new_authentication.is_ok());
        assert_eq!(generated_during_restart, 1);
        assert_eq!(generated_after_authentication, 2);
    }

    #[test]
    fn should_share_lazy_authentication_hashes_across_cassie_clones() {
        // Arrange
        let path = test_path("shared-hashes");
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password,
            ..crate::config::CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("Cassie");
        let cloned = cassie.clone();
        reset_password_hash_generation_count();

        // Act
        let wrong_password = fixture_password();
        let first = cassie.authenticate_principal("root", Some(&wrong_password), None);
        let generated_after_first = password_hash_generation_count();
        let second = cloned.authenticate_principal("root", Some(&wrong_password), None);
        let generated_after_second = password_hash_generation_count();
        drop(cloned);
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);

        // Assert
        assert!(matches!(first, Err(CassieError::Unauthorized)));
        assert!(matches!(second, Err(CassieError::Unauthorized)));
        assert_eq!(generated_after_first, 2);
        assert_eq!(generated_after_second, 2);
    }

    /// Refs #2072.
    #[test]
    fn should_verify_only_admitted_network_logins_when_buckets_are_exhausted() {
        // Arrange
        let password = fixture_password();
        let config = crate::config::CassieRuntimeConfig {
            password: password.clone(),
            auth_user_attempts_per_minute: 1,
            auth_ip_attempts_per_minute: 1,
            ..crate::config::CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_in_memory_with_config(config).unwrap();
        cassie.startup().unwrap();
        let wrong = fixture_password();
        let attempt = |user: &str, candidate: &str, peer: u8| {
            let before = PASSWORD_VERIFICATION_COUNT.get();
            let login = cassie.authenticate_network_principal(
                user,
                Some(candidate),
                None,
                std::net::Ipv4Addr::new(127, 0, 0, peer).into(),
            );
            (login, PASSWORD_VERIFICATION_COUNT.get() - before)
        };

        // Act
        let first = attempt("root", &password, 1);
        let repeated = attempt("root", &password, 1);
        let known = attempt("root", &wrong, 1);
        let unknown = attempt("missing", &wrong, 2);
        let limited_user = attempt("ROOT", &password, 3);
        let limited_peer = attempt("another", &wrong, 2);

        // Assert
        for (login, count) in [first, repeated] {
            assert!(login.is_ok());
            assert_eq!(count, 1);
        }
        for (login, count) in [known, unknown] {
            assert!(matches!(login, Err(CassieError::Unauthorized)));
            assert_eq!(count, 1);
        }
        for (login, count) in [limited_user, limited_peer] {
            assert!(matches!(login, Err(CassieError::AuthenticationRateLimited)));
            assert_eq!(count, 0);
        }
    }

    #[test]
    fn should_verify_invalid_user_password_with_constant_cost() {
        // Arrange
        let (cassie, path) = cassie_with_config(
            "constant-cost-auth",
            crate::config::CassieRuntimeConfig::default(),
        );
        PASSWORD_VERIFICATION_COUNT.with(|count| count.set(0));
        let wrong_password = fixture_password();

        // Act
        let known = cassie.authenticate_principal("root", Some(&wrong_password), None);
        let known_count = PASSWORD_VERIFICATION_COUNT.with(std::cell::Cell::get);
        PASSWORD_VERIFICATION_COUNT.with(|count| count.set(0));
        let unknown = cassie.authenticate_principal("missing-user", Some(&wrong_password), None);
        let unknown_count = PASSWORD_VERIFICATION_COUNT.with(std::cell::Cell::get);

        // Assert
        assert!(matches!(known, Err(CassieError::Unauthorized)));
        assert!(matches!(unknown, Err(CassieError::Unauthorized)));
        assert_eq!(known_count, 1);
        assert_eq!(unknown_count, 1);
        drop(cassie);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn should_reject_missing_or_empty_password_for_role_with_empty_password_hash() {
        // Arrange
        let empty_password = String::new();
        let empty_password_hash = hash_password(&empty_password).expect("empty password hash");
        let role = RoleMeta::login("legacy_empty_password", empty_password_hash.clone());
        let dummy_password_hash =
            hash_password(&uuid::Uuid::new_v4().to_string()).expect("dummy password hash");
        let valid_password = uuid::Uuid::new_v4().to_string();
        let valid_password_hash = hash_password(&valid_password).expect("valid password hash");
        let valid_role = RoleMeta::login("non_empty_password", valid_password_hash);
        let root_role = RoleMeta::bootstrap_admin("root", Some(empty_password_hash));

        // Act
        let missing = Cassie::validate_role_credentials(&role, None, false, &dummy_password_hash);
        let empty = Cassie::validate_role_credentials(
            &role,
            Some(&empty_password),
            false,
            &dummy_password_hash,
        );
        let valid = Cassie::validate_role_credentials(
            &valid_role,
            Some(&valid_password),
            false,
            &dummy_password_hash,
        );
        let root_missing =
            Cassie::validate_role_credentials(&root_role, None, false, &dummy_password_hash);
        let root_empty = Cassie::validate_role_credentials(
            &root_role,
            Some(&empty_password),
            false,
            &dummy_password_hash,
        );

        // Assert
        assert!(matches!(missing, Err(CassieError::Unauthorized)));
        assert!(matches!(empty, Err(CassieError::Unauthorized)));
        assert!(matches!(root_missing, Err(CassieError::Unauthorized)));
        assert!(matches!(root_empty, Err(CassieError::Unauthorized)));
        assert!(valid.is_ok());
    }
}
