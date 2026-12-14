use super::{DataSourceId, DataSourceKind, Event, Payload, Reading, parse_csv};
use futures_util::StreamExt;
use reqwest::{Client, redirect::Policy};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{Notify, mpsc},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

const MAX_DATA_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NETWORK_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
const INITIAL_DELAY: Duration = Duration::from_millis(500);
type Stamp = (SystemTime, u64);

pub(super) fn json(bytes: &[u8]) -> Reading {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    serde_json::from_slice(bytes)
        .map(Payload::Json)
        .map_err(|_| "Invalid JSON")
}

pub(super) fn local_path(path: &str) -> Result<&Path, &'static str> {
    let disk = Path::new(path);
    // Also reject Windows network/device syntax in presets opened on Unix.
    #[cfg(not(windows))]
    if [r"\\", "//", r"\/", r"/\"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return Err("Expected a local disk path");
    }
    crate::title::check_local_path(disk).map_err(|_| "Expected a local disk path")?;
    Ok(disk)
}

fn read_file(
    kind: &DataSourceKind,
    previous: Option<Stamp>,
) -> Result<Option<(Payload, Option<Stamp>)>, &'static str> {
    let (path, csv) = match kind {
        DataSourceKind::JsonFile { path, .. } => (path, None),
        DataSourceKind::CsvFile {
            path,
            delimiter,
            has_header,
            ..
        } => (path, Some((*delimiter, *has_header))),
        _ => unreachable!(),
    };
    let path = local_path(path)?;
    let metadata = fs::metadata(path).map_err(|_| "Cannot inspect data file")?;
    if !metadata.is_file() {
        return Err("Expected a regular file");
    }
    if metadata.len() > MAX_DATA_FILE_BYTES {
        return Err("Data file exceeds 4 MiB");
    }
    let stamp = metadata.modified().ok().map(|time| (time, metadata.len()));
    if stamp.is_some() && stamp == previous {
        return Ok(None);
    }
    let file = fs::File::open(path).map_err(|_| "Cannot open data file")?;
    let mut bytes = Vec::new();
    file.take(MAX_DATA_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read data file")?;
    if bytes.len() as u64 > MAX_DATA_FILE_BYTES {
        return Err("Data file exceeds 4 MiB");
    }
    let payload = if let Some((delimiter, header)) = csv {
        Payload::Csv(parse_csv(
            std::str::from_utf8(&bytes).map_err(|_| "Invalid UTF-8")?,
            delimiter,
            header,
        ))
    } else {
        json(&bytes)?
    };
    Ok(Some((payload, stamp)))
}

fn client(with_headers: bool) -> Result<Client, &'static str> {
    let limited = Policy::limited(3);
    // Never forward custom credentials (including arbitrary X-* headers) to another origin.
    let policy = if with_headers {
        Policy::custom(move |attempt| {
            if attempt
                .previous()
                .first()
                .is_some_and(|url| url.origin() != attempt.url().origin())
            {
                attempt.stop()
            } else {
                limited.redirect(attempt)
            }
        })
    } else {
        limited
    };
    Client::builder()
        .timeout(TIMEOUT)
        .redirect(policy)
        .referer(false)
        .build()
        .map_err(|_| "Cannot initialize HTTP client")
}

async fn http(client: &Client, url: &str, headers: &BTreeMap<String, String>) -> Reading {
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let mut response = request.send().await.map_err(|_| "HTTP request failed")?;
    if !response.status().is_success() {
        return Err("HTTP response was not successful");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "HTTP read failed")? {
        if chunk.len() > MAX_NETWORK_BYTES - bytes.len() {
            return Err("HTTP response exceeds 2 MiB");
        }
        bytes.extend_from_slice(&chunk);
    }
    json(&bytes)
}

struct Worker {
    id: DataSourceId,
    refresh: Arc<Notify>,
    tx: mpsc::Sender<Event>,
}

impl Worker {
    async fn emit(&self, reading: Reading) {
        let _ = self
            .tx
            .send(Event {
                id: self.id,
                generation: self.refresh.clone(),
                reading,
            })
            .await;
    }

    async fn poll(&self, kind: &DataSourceKind) {
        let mut previous = None;
        let mut cached = None;
        loop {
            let ms = match kind {
                DataSourceKind::HttpJson {
                    url,
                    headers,
                    poll_interval_ms,
                } => {
                    let client = cached.get_or_insert_with(|| client(!headers.is_empty()));
                    let reading = match client {
                        Ok(client) => tokio::select! {
                            () = self.refresh.notified() => continue,
                            result = http(client, url, headers) => result,
                        },
                        Err(message) => Err(*message),
                    };
                    self.emit(reading).await;
                    *poll_interval_ms
                }
                DataSourceKind::JsonFile {
                    poll_interval_ms, ..
                }
                | DataSourceKind::CsvFile {
                    poll_interval_ms, ..
                } => {
                    let config = kind.clone();
                    match tokio::task::spawn_blocking(move || read_file(&config, previous))
                        .await
                        .unwrap_or(Err("File worker failed"))
                    {
                        Ok(Some((payload, stamp))) => {
                            previous = stamp;
                            self.emit(Ok(payload)).await;
                        }
                        Err(message) => {
                            previous = None;
                            self.emit(Err(message)).await;
                        }
                        Ok(None) => {}
                    }
                    *poll_interval_ms
                }
                DataSourceKind::WebSocketJson { .. } => unreachable!(),
            };
            tokio::select! {
                () = self.refresh.notified() => previous = None,
                () = sleep(Duration::from_millis(ms.into())) => {}
            }
        }
    }

    async fn websocket(&self, url: &str) {
        let mut delay = INITIAL_DELAY;
        loop {
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_NETWORK_BYTES))
                .max_frame_size(Some(MAX_NETWORK_BYTES));
            let connect = connect_async_with_config(url, Some(config), false);
            if let Ok(Ok((mut socket, _))) = timeout(TIMEOUT, connect).await {
                while let Some(Ok(frame)) = socket.next().await {
                    match frame {
                        Message::Text(text) => {
                            delay = INITIAL_DELAY;
                            self.emit(json(text.as_bytes())).await;
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
            self.emit(Err("WebSocket disconnected")).await;
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(10));
        }
    }
}

pub(super) async fn run(
    id: DataSourceId,
    kind: DataSourceKind,
    refresh: Arc<Notify>,
    tx: mpsc::Sender<Event>,
    stop: CancellationToken,
) {
    let worker = Worker { id, refresh, tx };
    let work = async {
        if let DataSourceKind::WebSocketJson { url } = &kind {
            loop {
                tokio::select! {
                    () = worker.refresh.notified() => {}
                    () = worker.websocket(url) => break,
                }
            }
        } else {
            worker.poll(&kind).await;
        }
    };
    Box::pin(stop.run_until_cancelled(work)).await;
}
