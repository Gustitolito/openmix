#![forbid(unsafe_code)]

mod config;
mod http;
mod protocol;
mod signaling;
mod state;

use std::{io, time::Duration};

use axum::serve as axum_serve;
use tokio::{net::TcpListener, time};

pub use config::{Config, ConfigError};
pub use protocol::{IceServer, Role, SignalMessage, SlotSummary, TallyState};

/// Serve the Call HTTP and WebSocket APIs on an already-bound listener.
pub async fn serve(listener: TcpListener, config: Config) -> io::Result<()> {
    let state = state::AppState::new(config);
    let router = http::router(state.clone());
    let cleanup = async {
        let interval = state.config.room_idle_ttl.min(Duration::from_secs(30));
        let mut timer = time::interval(interval);
        timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            state.expire_idle_rooms().await;
        }
    };
    tokio::select! {
        result = axum_serve(listener, router) => result,
        () = cleanup => unreachable!("room cleanup runs while the listener is active"),
    }
}
