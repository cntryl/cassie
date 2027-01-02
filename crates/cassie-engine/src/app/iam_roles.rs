//! IAM authorities bind to durable role and binding identities.

use std::net::IpAddr;
use std::sync::Arc;

use super::auth_rate_limit::AuthAttempt;
use super::{Cassie, CassieSession, RoleMeta};
use crate::config::{AWS_IAM_PGWIRE_SELECTOR, WORKLOAD_PGWIRE_SELECTOR};
use crate::sql::ast::AlterAwsIamBinding;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub struct AwsIamLoginAttempt(AuthAttempt);

#[derive(Debug)]
pub(super) struct AwsIamAuthority {
    issuer: String,
    role_arn: String,
    role_id: u64,
    binding_id: u64,
}

impl CassieSession {
    #[doc(hidden)]
    #[must_use]
    pub fn uses_aws_iam(&self) -> bool {
        self.aws_iam_authority.is_some()
    }

    pub(crate) fn catalog_role(&self, catalog: &crate::catalog::Catalog) -> Option<RoleMeta> {
        let role = catalog.get_role(&self.user);
        role.filter(|role| self.is_login_role(role)).filter(|role| {
            if let Some(authority) = self.external_role.as_deref() {
                return authority.matches_role(role);
            }
            self.aws_iam_authority.as_deref().is_none_or(|authority| {
                role.object_id == authority.role_id && role.aws_iam_login && !role.is_admin
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PgwireWorkloadSelectors {
    Disabled,
    AwsOnly,
    Workload,
}

impl PgwireWorkloadSelectors {
    pub(super) fn from_config(config: &crate::config::CassieRuntimeConfig) -> Self {
        if config.pgwire_workload_trust_file.is_some() || config.pgwire_workload_env.is_some() {
            Self::Workload
        } else if config.pgwire_aws_iam_trust_file.is_some() {
            Self::AwsOnly
        } else {
            Self::Disabled
        }
    }

    fn enabled(self) -> bool {
        self != Self::Disabled
    }
}

impl Cassie {
    #[doc(hidden)]
    #[must_use]
    pub fn is_workload_pgwire_selector(&self, user: &str) -> bool {
        (self.pgwire_workload_selectors.enabled()
            && user.trim().eq_ignore_ascii_case(AWS_IAM_PGWIRE_SELECTOR))
            || (self.pgwire_workload_selectors == PgwireWorkloadSelectors::Workload
                && user.trim().eq_ignore_ascii_case(WORKLOAD_PGWIRE_SELECTOR))
    }

    /// Checks that constructor and listener settings agree and that the selector is available.
    ///
    /// # Errors
    /// Returns an error if configured authentication cannot use its reserved startup user.
    #[doc(hidden)]
    pub fn validate_aws_iam_pgwire_selector(
        &self,
        listener_enabled: bool,
    ) -> Result<(), CassieError> {
        if listener_enabled != self.pgwire_workload_selectors.enabled()
            || (listener_enabled && self.lookup_role(AWS_IAM_PGWIRE_SELECTOR)?.is_some())
            || (self.pgwire_workload_selectors == PgwireWorkloadSelectors::Workload
                && self.lookup_role(WORKLOAD_PGWIRE_SELECTOR)?.is_some())
        {
            return Err(CassieError::Execution(
                "AWS IAM configuration or reserved pgwire startup selector conflicts".into(),
            ));
        }
        Ok(())
    }

    /// Acquires existing per-user and per-peer login admission before verifying a token.
    ///
    /// # Errors
    /// Returns an error when IAM is disabled or admission is exhausted.
    #[doc(hidden)]
    pub fn begin_aws_iam_login(&self, peer: IpAddr) -> Result<AwsIamLoginAttempt, CassieError> {
        if !self.pgwire_workload_selectors.enabled() {
            return Err(CassieError::Unauthorized);
        }
        self.auth_rate_limiter
            .consume(AWS_IAM_PGWIRE_SELECTOR, peer)
            .map(AwsIamLoginAttempt)
    }

    /// Creates the session for a verified issuer and exact IAM role.
    ///
    /// The network transport verifies the token before calling this boundary.
    ///
    /// # Errors
    /// Returns an error when the role or its database authorization is absent.
    #[doc(hidden)]
    pub fn complete_aws_iam_login(
        &self,
        attempt: AwsIamLoginAttempt,
        issuer: &str,
        role_arn: &str,
        database: Option<String>,
    ) -> Result<CassieSession, CassieError> {
        let (role, binding_id) = self
            .midge
            .aws_iam_role(issuer, role_arn)?
            .ok_or(CassieError::Unauthorized)?;
        let database = database.unwrap_or_else(|| self.default_database.clone());
        self.ensure_database_exists(&database)?;
        if !role.can_access_database(&database) {
            return Err(CassieError::InsufficientPrivilege);
        }
        let mut session = CassieSession::authenticated(role.name, Some(database), false);
        session.aws_iam_authority = Some(Arc::new(AwsIamAuthority {
            issuer: issuer.into(),
            role_arn: role_arn.into(),
            role_id: role.object_id,
            binding_id,
        }));
        let AwsIamLoginAttempt(attempt) = attempt;
        self.auth_rate_limiter.refund(&attempt);
        Ok(session)
    }

    pub(super) fn check_aws_iam_authority(
        &self,
        authority: &AwsIamAuthority,
        user: &str,
    ) -> Result<RoleMeta, CassieError> {
        self.midge
            .aws_iam_role(&authority.issuer, &authority.role_arn)?
            .filter(|(role, binding_id)| {
                role.name == user
                    && role.object_id == authority.role_id
                    && *binding_id == authority.binding_id
            })
            .map(|(role, _)| role)
            .ok_or(CassieError::Unauthorized)
    }

    pub(crate) fn create_aws_iam_role_in_database(
        &self,
        name: &str,
        if_not_exists: bool,
        database: &str,
    ) -> Result<(), CassieError> {
        let Some(normalized) = self.admit_new_role(name, if_not_exists)? else {
            return Ok(());
        };
        let mut role = RoleMeta::new(normalized, true, false, None);
        role.aws_iam_login = true;
        self.store_new_role(role, database, if_not_exists)
    }

    pub(crate) fn alter_aws_iam_role_binding(
        &self,
        name: &str,
        binding: &AlterAwsIamBinding,
    ) -> Result<(), CassieError> {
        let role = self
            .find_role(name)?
            .ok_or_else(|| CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: name.to_owned(),
            })?;
        if !role.aws_iam_login || role.is_admin || role.object_id == 0 {
            return Err(CassieError::InsufficientPrivilege);
        }
        let valid = if binding.workload {
            valid_workload_binding(&binding.issuer, &binding.role_arn)
        } else {
            valid_issuer(&binding.issuer) && valid_role_arn(&binding.role_arn)
        };
        if !valid {
            return Err(CassieError::Planner(
                "invalid issuer or subject for the selected workload binding".into(),
            ));
        }
        self.midge.update_aws_iam_role_binding(
            &role,
            &binding.issuer,
            &binding.role_arn,
            binding.bind,
        )?;
        Ok(())
    }
}

fn valid_issuer(issuer: &str) -> bool {
    issuer
        .strip_prefix("https://")
        .and_then(|host| host.strip_suffix(".tokens.sts.global.api.aws"))
        .is_some_and(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn valid_role_arn(arn: &str) -> bool {
    arn.strip_prefix("arn:aws:iam::")
        .and_then(|rest| rest.split_once(":role/"))
        .is_some_and(|(account, role)| {
            account.len() == 12
                && account.bytes().all(|b| b.is_ascii_digit())
                && (1..=580).contains(&role.len())
                && !role.ends_with('/')
                && role.bytes().all(|b| b.is_ascii_graphic())
        })
}

fn valid_workload_binding(issuer: &str, subject: &str) -> bool {
    if valid_issuer(issuer) {
        return valid_role_arn(subject);
    }
    if issuer == "https://accounts.google.com" {
        return (1..=32).contains(&subject.len())
            && subject.bytes().all(|byte| byte.is_ascii_digit());
    }
    let tenant = issuer
        .strip_prefix("https://sts.windows.net/")
        .and_then(|v| v.strip_suffix('/'))
        .or_else(|| {
            issuer
                .strip_prefix("https://login.microsoftonline.com/")
                .and_then(|v| v.strip_suffix("/v2.0"))
        });
    let valid_guid = |value: &str| {
        value.len() == 36
            && uuid::Uuid::parse_str(value).is_ok_and(|guid| guid.to_string() == value)
    };
    (tenant.is_some_and(valid_guid) && valid_guid(subject))
        || (crate::config::valid_kubernetes_issuer(issuer)
            && crate::config::kubernetes_service_account(subject).is_some())
}
