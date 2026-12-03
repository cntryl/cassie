use std::fmt;
use std::future::pending;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::time::{Instant, Interval, MissedTickBehavior};

const CHECK_PERIOD: Duration = Duration::from_secs(60);
const WARNING_WINDOW: time::Duration = time::Duration::days(30);

pub(crate) struct ValidatedIdentity {
    pub(super) key: Arc<CertifiedKey>,
    pub(super) expires_at: OffsetDateTime,
}

pub(crate) struct ServerTls {
    pub(super) config: Arc<ServerConfig>,
    active: Arc<ActiveIdentity>,
}

impl ServerTls {
    pub(crate) fn new(config: ServerConfig, active: Arc<ActiveIdentity>) -> Self {
        Self {
            config: Arc::new(config),
            active,
        }
    }
}

impl fmt::Debug for ServerTls {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ServerTls").finish_non_exhaustive()
    }
}

pub(crate) struct ActiveIdentity {
    protocol: &'static str,
    state: RwLock<IdentityState>,
}

struct IdentityState {
    identity: ValidatedIdentity,
    // None before serving starts or after the listener stops.
    warning: Option<Warning>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Warning {
    OutsideWindow,
    Expiring,
    Expired,
}

impl ActiveIdentity {
    pub(crate) fn new(protocol: &'static str, identity: ValidatedIdentity) -> Self {
        Self {
            protocol,
            state: RwLock::new(IdentityState {
                identity,
                warning: None,
            }),
        }
    }

    pub(crate) fn key(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.state.read().expect("TLS identity lock").identity.key)
    }

    #[cfg(test)]
    pub(crate) fn expires_at(&self) -> OffsetDateTime {
        self.state
            .read()
            .expect("TLS identity lock")
            .identity
            .expires_at
    }

    pub(crate) fn install(
        &self,
        identity: ValidatedIdentity,
        now: OffsetDateTime,
    ) -> Arc<CertifiedKey> {
        let mut state = self.state.write().expect("TLS identity lock");
        if state.identity.key.cert != identity.key.cert {
            state.identity = identity;
            if state.warning.is_some() {
                state.warning = Some(Warning::OutsideWindow);
                self.report(state.identity.expires_at, "replacement");
                self.warn_if_due(&mut state, now);
            }
        }
        Arc::clone(&state.identity.key)
    }

    fn start(&self, now: OffsetDateTime) {
        let mut state = self.state.write().expect("TLS identity lock");
        state.warning = Some(Warning::OutsideWindow);
        self.report(state.identity.expires_at, "startup");
        self.warn_if_due(&mut state, now);
    }

    fn stop(&self) {
        self.state.write().expect("TLS identity lock").warning = None;
    }

    fn report(&self, expires_at: OffsetDateTime, change: &str) {
        tracing::info!(
            target: "cassie::tls",
            protocol = %self.protocol,
            expires_at = %format_expiry(expires_at),
            %change,
            "active TLS leaf certificate expiry"
        );
    }

    fn check_expiry(&self, now: OffsetDateTime) {
        self.warn_if_due(&mut self.state.write().expect("TLS identity lock"), now);
    }

    fn warn_if_due(&self, state: &mut IdentityState, now: OffsetDateTime) {
        let Some(previous) = state.warning else {
            return;
        };
        let expires_at = state.identity.expires_at;
        let (warning, status) = if expires_at <= now {
            (Warning::Expired, "expired")
        } else if expires_at - now <= WARNING_WINDOW {
            (Warning::Expiring, "expiring")
        } else {
            return;
        };
        if warning > previous {
            state.warning = Some(warning);
            tracing::warn!(
                target: "cassie::tls",
                protocol = %self.protocol,
                expires_at = %format_expiry(expires_at),
                %status,
                "active TLS leaf certificate expiry warning"
            );
        }
    }
}

fn format_expiry(expires_at: OffsetDateTime) -> String {
    expires_at
        .format(&Rfc3339)
        .unwrap_or_else(|_| expires_at.to_string())
}

/// A TLS listener polls this alongside accept and shutdown. Plaintext has no timer.
pub(crate) struct ExpiryObserver(Option<(Arc<ActiveIdentity>, Interval)>);

impl ExpiryObserver {
    pub(crate) fn start(
        tls: Option<ServerTls>,
        now: OffsetDateTime,
    ) -> (Option<Arc<ServerConfig>>, Self) {
        match tls {
            Some(ServerTls { config, active }) => (Some(config), Self::observe(active, now)),
            None => (None, Self(None)),
        }
    }

    fn observe(active: Arc<ActiveIdentity>, now: OffsetDateTime) -> Self {
        active.start(now);
        let mut interval = tokio::time::interval_at(Instant::now() + CHECK_PERIOD, CHECK_PERIOD);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self(Some((active, interval)))
    }

    pub(crate) async fn tick(&mut self, clock: impl FnOnce() -> OffsetDateTime) {
        if let Some((active, interval)) = self.0.as_mut() {
            interval.tick().await;
            active.check_expiry(clock());
        } else {
            pending::<()>().await;
        }
    }
}

impl Drop for ExpiryObserver {
    fn drop(&mut self) {
        if let Some((active, _)) = &self.0 {
            active.stop();
        }
    }
}

#[cfg(test)]
#[path = "expiry_tests.rs"]
mod tests;
