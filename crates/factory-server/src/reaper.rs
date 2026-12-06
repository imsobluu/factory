use crate::ServerEvent;
use factory_core::StateStore;
use factory_store::SqliteStore;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};

/// Periodically re-queue (or fail past `max_attempts`) runs whose worker stopped renewing its lease,
/// e.g. an intermittent laptop that went to sleep mid-run.
pub fn spawn_lease_reaper(
    store: Arc<SqliteStore>,
    interval: Duration,
    events: broadcast::Sender<ServerEvent>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval.max(Duration::from_millis(50)));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                // Also fires if the sender is dropped.
                _ = shutdown.wait_for(|stop| *stop) => break,
            }
            let store = store.clone();
            match tokio::task::spawn_blocking(move || store.reap_expired_leases()).await {
                Ok(Ok(0)) => {}
                Ok(Ok(reaped)) => {
                    tracing::info!(reaped, "reaped expired run leases");
                    let _ = events.send(ServerEvent {
                        kind: "run_updated",
                        data: json!({ "type": "leases_reaped", "reaped": reaped }),
                    });
                }
                Ok(Err(e)) => tracing::warn!(error = %e, "lease reaper failed"),
                Err(e) => tracing::error!(error = %e, "lease reaper task panicked"),
            }
        }
    })
}
