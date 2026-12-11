use crate::{Result, WorkerError};
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use chrono::{DateTime, Utc};
use factory_core::build_id;
use serde::Serialize;
use std::{future::IntoFuture, net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch, time::Instant};

#[derive(Default)]
pub(crate) struct Health {
    connected: bool,
    last_heartbeat: Option<(DateTime<Utc>, Instant)>,
    pub(crate) active_runs: usize,
}

impl Health {
    pub(crate) fn record_heartbeat(&mut self, lease_ttl_sec: u32) {
        self.connected = true;
        self.last_heartbeat = Some((
            Utc::now(),
            Instant::now() + Duration::from_secs(lease_ttl_sec.into()),
        ));
    }

    pub(crate) fn disconnect(&mut self) {
        self.connected = false;
    }

    fn is_healthy(&self, now: Instant) -> bool {
        self.connected
            && self
                .last_heartbeat
                .is_some_and(|(_, expires)| now < expires)
    }
}

#[derive(Serialize)]
struct Snapshot {
    ok: bool,
    worker_id: String,
    connected: bool,
    active_runs: usize,
    last_heartbeat_at: Option<DateTime<Utc>>,
    build_id: &'static str,
}

pub(crate) async fn bind(addr: SocketAddr) -> Result<TcpListener> {
    if !addr.ip().is_loopback() {
        return Err(WorkerError::Invalid(
            "worker health bind address must be loopback".into(),
        ));
    }
    Ok(TcpListener::bind(addr).await?)
}

async fn health(
    State((worker_id, state)): State<(String, watch::Receiver<Health>)>,
) -> (StatusCode, Json<Snapshot>) {
    let state = state.borrow();
    let ok = state.is_healthy(Instant::now());
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(Snapshot {
            ok,
            worker_id,
            connected: ok,
            active_runs: state.active_runs,
            last_heartbeat_at: state.last_heartbeat.map(|(at, _)| at),
            build_id: build_id(),
        }),
    )
}

pub(crate) async fn serve(
    listener: TcpListener,
    worker_id: String,
    state: watch::Receiver<Health>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let mut stopping = stop.clone();
    let app = Router::new()
        .route("/health", get(health))
        .with_state((worker_id, state));
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = stopping.wait_for(|stop| *stop).await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result?,
        _ = async { let _ = stop.wait_for(|stop| *stop).await; } => {
            // Bound the drain time even if a local client stalls.
            if let Ok(result) = tokio::time::timeout(Duration::from_secs(1), &mut server).await {
                result?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_non_loopback_addresses() {
        for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0", "[::ffff:127.0.0.1]:0"] {
            let result = bind(addr.parse().unwrap()).await;
            assert!(matches!(result, Err(WorkerError::Invalid(_))), "{addr}");
        }
    }

    #[test]
    fn health_expires_at_the_lease_ttl_and_recovers_on_a_new_heartbeat() {
        let mut state = Health::default();
        assert!(!state.is_healthy(Instant::now()));
        state.record_heartbeat(5);
        let (at, expiry) = state.last_heartbeat.unwrap();
        assert!(state.is_healthy(expiry - Duration::from_nanos(1)));
        assert!(!state.is_healthy(expiry));
        state.disconnect();
        assert!(!state.is_healthy(Instant::now()));
        assert_eq!(state.last_heartbeat.unwrap().0, at);
        state.record_heartbeat(5);
        assert!(state.is_healthy(Instant::now()));
    }
}
