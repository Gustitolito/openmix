use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_util::sync::CancellationToken;

pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reliable responses are queued in order. A single replaceable slot holds telemetry.
pub(crate) struct Outbound<T> {
    reliable: mpsc::Sender<T>,
    latest: watch::Sender<Option<T>>,
}

pub(crate) struct OutboundReader<T> {
    reliable: mpsc::Receiver<T>,
    latest: watch::Receiver<Option<T>>,
}

pub(crate) fn channel<T: Clone>(capacity: usize) -> (Outbound<T>, OutboundReader<T>) {
    let (reliable, queued) = mpsc::channel(capacity);
    let (latest, telemetry) = watch::channel(None);
    (
        Outbound { reliable, latest },
        OutboundReader {
            reliable: queued,
            latest: telemetry,
        },
    )
}

impl<T> Outbound<T> {
    pub async fn send(&self, value: T, shutdown: &CancellationToken) -> bool {
        tokio::select! {
            () = shutdown.cancelled() => false,
            result = time::timeout(WRITE_TIMEOUT, self.reliable.send(value)) => matches!(result, Ok(Ok(()))),
        }
    }

    pub fn update(&self, value: Option<T>) {
        self.latest.send_replace(value);
    }
}

impl<T: Clone> OutboundReader<T> {
    pub async fn recv(&mut self) -> Option<T> {
        loop {
            tokio::select! {
                biased;
                value = self.reliable.recv() => return value,
                result = self.latest.changed() => {
                    if result.is_ok() {
                        if let Some(value) = self.latest.borrow_and_update().clone() { return Some(value); }
                    } else {
                        return self.reliable.recv().await;
                    }
                }
            }
        }
    }
}
