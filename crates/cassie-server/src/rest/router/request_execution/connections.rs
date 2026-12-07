//! Admission and task ownership for accepted REST sockets.

use std::convert::Infallible;

use super::{
    serve_admission_rejection_until, serve_application, serve_tls_application, AcceptedConnection,
    Arc, Cassie, Duration, Instant, Semaphore,
};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

tokio::task_local! {
    pub(super) static CONNECTION_WORK: mpsc::Sender<Infallible>;
}

pub(super) fn current_work() -> Option<mpsc::Sender<Infallible>> {
    CONNECTION_WORK.try_with(Clone::clone).ok()
}

pub(super) struct AcceptedConnections {
    pub(super) tasks: JoinSet<()>,
    admission: Arc<Semaphore>,
    handshakes: Arc<Semaphore>,
    overflow: Arc<Semaphore>,
    rejected: u64,
    last_summary: Instant,
}

impl AcceptedConnections {
    pub(super) fn new(cassie: &Cassie) -> Self {
        let limits = cassie.runtime().limits();
        Self {
            tasks: JoinSet::new(),
            admission: Arc::new(Semaphore::new(limits.rest_max_connections.max(1))),
            handshakes: Arc::new(Semaphore::new(
                limits.rest_max_pending_tls_handshakes.max(1),
            )),
            overflow: Arc::new(Semaphore::new(limits.rest_max_overflow_connections.max(1))),
            rejected: 0,
            last_summary: Instant::now(),
        }
    }

    pub(super) fn spawn(
        &mut self,
        stream: TcpStream,
        tls_config: Option<Arc<rustls::ServerConfig>>,
        context: AcceptedConnection,
    ) {
        let runtime = context.cassie.runtime();
        let permit = Arc::clone(&self.admission).try_acquire_owned();
        let handshake = if tls_config.is_some() {
            Arc::clone(&self.handshakes).try_acquire_owned().map(Some)
        } else {
            Ok(None)
        };
        if permit.is_err() {
            runtime.record_rest_admission("connection_saturated");
        }
        if handshake.is_err() {
            runtime.record_rest_admission("handshake_saturated");
        }
        let (Ok(permit), Ok(handshake)) = (permit, handshake) else {
            tracing::trace!(
                target: "cassie::http_diagnostics",
                peer = %context.peer, listener = %context.listener,
                "REST TCP connection rejected by admission"
            );
            self.spawn_rejection(stream, tls_config, context);
            return;
        };

        runtime.record_rest_admission("connection_admitted");
        self.tasks.spawn(async move {
            let _permit = permit;
            if let Some(config) = tls_config {
                serve_tls_application(stream, config, handshake, context).await;
            } else {
                serve_application(stream, context, false).await;
            }
        });
    }

    fn spawn_rejection(
        &mut self,
        stream: TcpStream,
        tls_config: Option<Arc<rustls::ServerConfig>>,
        context: AcceptedConnection,
    ) {
        self.rejected = self.rejected.saturating_add(1);
        if self.last_summary.elapsed() >= Duration::from_secs(10) {
            tracing::warn!(target: "rest", rejected = self.rejected, "connection admission saturated");
            self.last_summary = Instant::now();
            self.rejected = 0;
        }
        let runtime = Arc::clone(context.cassie.runtime());
        let Ok(overflow_permit) = Arc::clone(&self.overflow).try_acquire_owned() else {
            runtime.record_rest_admission("overflow_saturated");
            return;
        };

        runtime.record_rest_admission("overflow_admitted");
        let write_timeout = Duration::from_millis(runtime.limits().rest_write_timeout_ms);
        let overflow_guard = runtime.begin_overflow(false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let handshakes = Arc::clone(&self.handshakes);
        let shutdown = context.shutdown;
        self.tasks.spawn(async move {
            let _permit = overflow_permit;
            let _guard = overflow_guard;
            tokio::select! {
                biased;
                () = shutdown.wait() => {}
                () = serve_admission_rejection_until(
                    stream, tls_config, write_timeout, handshakes, runtime, deadline,
                ) => {}
            }
        });
    }
}
