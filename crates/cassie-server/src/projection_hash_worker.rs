use std::sync::Arc;
use std::time::Duration;

use cassie::app::ProjectionHashRepairOwner;
use cassie::shutdown::Shutdown;
use cassie::Cassie;

const REPAIR_INTERVAL: Duration = Duration::from_millis(100);

/// Give a bounded page to the blocking pool on each turn with pending work.
pub(super) async fn run(
    mut owner: ProjectionHashRepairOwner,
    cassie: Arc<Cassie>,
    shutdown: Arc<Shutdown>,
) {
    loop {
        tokio::select! {
            biased;
            () = shutdown.wait() => return,
            () = tokio::time::sleep(REPAIR_INTERVAL) => {}
        }
        if !owner.has_work() {
            continue;
        }
        let stop = Arc::clone(&shutdown);
        match tokio::task::spawn_blocking(move || {
            let result = if stop.is_requested() {
                Ok(())
            } else {
                owner.advance()
            };
            (owner, result)
        })
        .await
        {
            Ok((returned, result)) => {
                owner = returned;
                if let Err(error) = result {
                    tracing::warn!(%error, "Deferred projection hash repair failed");
                    if cassie.check_storage_recovery_required().is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Deferred projection hash repair task failed");
                return;
            }
        }
    }
}
