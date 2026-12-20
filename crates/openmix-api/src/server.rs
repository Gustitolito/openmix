//! Listener lifecycle shared by HTTP, WebSocket and TCP.
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore},
    task::{JoinHandle, JoinSet},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::http::TicketCache;
use crate::{ApiConfig, ApiDispatcher, ApiError, AuthMode, CommandSink, shortcuts::ShortcutEngine};

const HTTP_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct ApiServer;

#[derive(Debug)]
pub struct ApiServerHandle {
    pub http_addr: SocketAddr,
    pub tcp_addr: SocketAddr,
    shutdown: CancellationToken,
    task: JoinHandle<Result<(), ApiError>>,
    shortcuts: ShortcutEngine,
}

impl ApiServerHandle {
    #[must_use]
    pub fn shortcuts(&self) -> &ShortcutEngine {
        &self.shortcuts
    }

    pub fn cancel(&self) {
        self.shutdown.cancel();
    }
    pub async fn wait(self) -> Result<(), ApiError> {
        self.task
            .await
            .map_err(|error| ApiError::Io(error.to_string()))?
    }
}

#[derive(Debug)]
pub(crate) struct ServerState {
    pub started_at: Instant,
    pub config: ApiConfig,
    pub shortcuts: ShortcutEngine,
    pub shutdown: CancellationToken,
    pub connections: Arc<Semaphore>,
    pub ws_clients: Arc<AtomicUsize>,
    pub tcp_clients: Arc<AtomicUsize>,
    pub sessions: TaskTracker,
    pub tickets: TicketCache,
    pub media_jobs: openmix_video::media_job::MediaJobService,
    pub export_validations: Arc<Semaphore>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalSocketIp(pub IpAddr);

impl ServerState {
    pub fn dispatcher(&self) -> &ApiDispatcher {
        self.shortcuts.dispatcher()
    }
    pub fn admit(&self, websocket: bool) -> Option<Client> {
        let permit = self.connections.clone().try_acquire_owned().ok()?;
        let counter = if websocket {
            &self.ws_clients
        } else {
            &self.tcp_clients
        };
        counter.fetch_add(1, Ordering::Relaxed);
        Some(Client {
            _permit: permit,
            counter: counter.clone(),
        })
    }
    pub fn xml(&self) -> Result<String, ApiError> {
        let sink = self.dispatcher().sink();
        crate::xml::render_snapshot(
            &sink.snapshot(),
            &sink.meters(),
            &self.config.xml_root_mode,
            sink.preset_name().as_deref(),
        )
    }
}

#[derive(Debug)]
pub(crate) struct Client {
    _permit: OwnedSemaphorePermit,
    counter: Arc<AtomicUsize>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ApiServer {
    /// When supplied, the shortcut engine provides the shared dispatcher and backend bindings.
    pub async fn serve(
        config: ApiConfig,
        sink: Arc<dyn CommandSink>,
        shortcuts: Option<ShortcutEngine>,
        shutdown: CancellationToken,
    ) -> Result<ApiServerHandle, ApiError> {
        config.validate()?;
        let http = TcpListener::bind(config.effective_http_bind()).await?;
        let tcp = TcpListener::bind(config.tcp_bind).await?;
        let http_addr = http.local_addr()?;
        let tcp_addr = tcp.local_addr()?;
        if (!http_addr.ip().is_loopback() || !tcp_addr.ip().is_loopback())
            && matches!(config.auth.mode, AuthMode::None)
        {
            tracing::warn!(
                "OpenMix API is listening on a non-loopback address without authentication"
            );
        }
        if shortcuts
            .as_ref()
            .is_some_and(|engine| !engine.dispatcher().uses_sandbox(&config))
        {
            return Err(ApiError::invalid(
                "preset_sandbox_dir",
                "shortcut dispatcher and server must use the same preset sandbox",
            ));
        }
        let shutdown = shutdown.child_token();
        let shortcuts = shortcuts.unwrap_or_else(|| {
            ShortcutEngine::new(
                ApiDispatcher::new(sink, &config, shutdown.child_token()),
                &shutdown,
            )
        });
        let state = Arc::new(ServerState {
            media_jobs: openmix_video::media_job::MediaJobService::new(
                openmix_video::FfmpegCliBackend::new(openmix_video::FfmpegPaths::default()),
            ),
            export_validations: Arc::new(Semaphore::new(
                openmix_video::media_job::DEFAULT_MAX_EXPORT_JOBS,
            )),
            started_at: Instant::now(),
            connections: Arc::new(Semaphore::new(
                config.max_connections.min(Semaphore::MAX_PERMITS),
            )),
            ws_clients: Arc::default(),
            tcp_clients: Arc::default(),
            sessions: TaskTracker::new(),
            tickets: TicketCache::default(),
            config,
            shortcuts,
            shutdown: shutdown.clone(),
        });
        let app = crate::http::router(&state)?;
        state.shortcuts.start();
        let shortcuts = state.shortcuts.clone();
        let task = tokio::spawn(async move {
            let mut http = tokio::spawn(listen_http(
                http,
                app,
                state.shutdown.clone(),
                state.config.max_connections,
            ));
            let mut tcp = tokio::spawn(crate::tcp::listen(tcp, state.clone()));
            let result = tokio::select! {
                () = state.shutdown.cancelled() => Ok(()),
                result = &mut http => result.map_err(|error| ApiError::Io(error.to_string())),
                result = &mut tcp => result.map_err(|error| ApiError::Io(error.to_string())),
            };
            state.shutdown.cancel();
            let drained = tokio::time::timeout(Duration::from_secs(2), async {
                let listeners = async {
                    if !http.is_finished() {
                        let _ = (&mut http).await;
                    }
                    if !tcp.is_finished() {
                        let _ = (&mut tcp).await;
                    }
                    state.sessions.close();
                    state.sessions.wait().await;
                };
                tokio::join!(
                    listeners,
                    state.shortcuts.stop(),
                    state.dispatcher().drain()
                );
            })
            .await;
            if drained.is_err() {
                http.abort();
                tcp.abort();
                tracing::debug!("API drain deadline reached");
            }
            result
        });
        Ok(ApiServerHandle {
            http_addr,
            tcp_addr,
            shutdown,
            task,
            shortcuts,
        })
    }
}

pub(crate) async fn accept_with_retry<T, F: Future<Output = io::Result<T>>>(
    protocol: &str,
    mut accept: impl FnMut() -> F,
) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(error) => {
                tracing::warn!(protocol, %error, "API connection accept failed");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
            }
        }
    }
}

async fn listen_http(
    listener: TcpListener,
    app: axum::Router,
    shutdown: CancellationToken,
    max_connections: usize,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            _ = clients.join_next(), if !clients.is_empty() => {},
            (stream, _) = accept_with_retry("HTTP", || listener.accept()), if clients.len() < max_connections => {
                let local_ip = stream.local_addr().ok().map(|addr| LocalSocketIp(addr.ip()));
                let router = hyper_util::service::TowerToHyperService::new(app.clone());
                let service = hyper::service::service_fn(move |mut request: hyper::Request<_>| {
                    if let Some(ip) = local_ip {
                        request.extensions_mut().insert(ip);
                    }
                    hyper::service::Service::call(&router, request)
                });
                let token = shutdown.clone();
                clients.spawn(async move {
                    let mut connection = std::pin::pin!(hyper::server::conn::http1::Builder::new()
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(HTTP_HEADER_TIMEOUT)
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .with_upgrades());
                    tokio::select! {
                        _ = &mut connection => {}
                        () = token.cancelled() => {
                            connection.as_mut().graceful_shutdown();
                            let _ = tokio::time::timeout(Duration::from_millis(250), &mut connection).await;
                        }
                    }
                });
            }
        }
    }
    while clients.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn accept_recovers_after_transient_errors_with_backoff() {
        let start = Instant::now();
        let mut attempts = [
            Err(io::ErrorKind::ConnectionAborted.into()),
            Err(io::ErrorKind::Other.into()),
            Ok(42),
        ]
        .into_iter();
        let connection =
            accept_with_retry("test", || std::future::ready(attempts.next().unwrap())).await;
        assert_eq!(connection, 42);
        assert_eq!(start.elapsed(), ACCEPT_RETRY_DELAY * 2);
    }
}
