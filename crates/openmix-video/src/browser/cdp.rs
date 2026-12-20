use super::{BrowserBackend, BrowserCommand, BrowserSession, discover_browser_binary};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use openmix_core::{BrowserKeyEvent as Key, BrowserMouseEvent as Mouse, WebBrowserConfig};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{io, process::Stdio, sync::Arc, thread, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc,
    time::{Instant, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type Latest = Arc<Mutex<std::result::Result<Option<Vec<u8>>, String>>>;

#[derive(Debug, Default, Clone)]
pub struct CdpBrowserBackend {
    #[cfg(test)]
    pub(super) process: Arc<Mutex<Option<(std::path::PathBuf, bool)>>>,
}

#[derive(Debug)]
struct Handle {
    cancel: CancellationToken,
    thread: Option<thread::JoinHandle<()>>,
    tx: mpsc::Sender<BrowserCommand>,
    latest: Latest,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl BrowserSession for Handle {
    fn send(&mut self, command: BrowserCommand) -> std::result::Result<(), String> {
        self.tx.try_send(command).map_err(|e| e.to_string())
    }
    fn take_frame(&mut self) -> std::result::Result<Option<Vec<u8>>, String> {
        self.latest
            .lock()
            .as_mut()
            .map(Option::take)
            .map_err(|e| e.clone())
    }
}

impl BrowserBackend for CdpBrowserBackend {
    fn open(
        &self,
        config: &WebBrowserConfig,
    ) -> std::result::Result<Box<dyn BrowserSession>, String> {
        config.validate().map_err(|e| e.to_string())?;
        let binary = discover_browser_binary()
            .ok_or("No Chromium-based browser found. Set OPENMIX_BROWSER_PATH.")?;
        let (tx, rx) = mpsc::channel(64);
        let mut handle = Handle {
            tx,
            cancel: CancellationToken::new(),
            latest: Arc::new(Mutex::new(Ok(None))),
            thread: None,
        };
        let latest = handle.latest.clone();
        let cancel = handle.cancel.clone();
        let config = config.clone();
        let backend = self.clone();
        handle.thread = Some(
            thread::Builder::new()
                .name("openmix-cdp".into())
                .spawn(move || {
                    let run = || -> Result<()> {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?
                            .block_on(backend.run(binary.path, config, rx, &latest, cancel))
                    };
                    if let Err(error) = run() {
                        *latest.lock() = Err(error.to_string());
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        Ok(Box::new(handle))
    }
}

impl CdpBrowserBackend {
    async fn run(
        &self,
        path: std::path::PathBuf,
        config: WebBrowserConfig,
        rx: mpsc::Receiver<BrowserCommand>,
        latest: &Latest,
        cancel: CancellationToken,
    ) -> Result<()> {
        let profile = tempfile::Builder::new()
            .prefix("openmix-browser-")
            .tempdir()?;
        let mut dir = std::ffi::OsString::from("--user-data-dir=");
        dir.push(profile.path());
        let mut cmd = Command::new(path);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .arg(dir)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-timer-throttling",
                "--disable-renderer-backgrounding",
                "--disable-backgrounding-occluded-windows",
                "--autoplay-policy=no-user-gesture-required",
                "--hide-scrollbars",
            ]);
        if config.mute_audio {
            cmd.arg("--mute-audio");
        }
        #[cfg(target_os = "linux")]
        cmd.arg("--disable-dev-shm-usage");
        if cancel.is_cancelled() {
            return Ok(());
        }
        let mut child = cmd.spawn()?;
        #[cfg(test)]
        {
            *self.process.lock() = Some((profile.path().to_owned(), false));
        }
        let stderr = child.stderr.take().expect("piped stderr");
        let connect = connect_devtools(stderr);
        let result = Box::pin(async {
            // Even when dropped mid-launch, give the endpoint a chance to
            // appear so Browser.close can shut down the whole process tree.
            tokio::pin!(connect);
            let socket = tokio::select! {
                () = cancel.cancelled() => timeout(Duration::from_secs(2), connect.as_mut()).await??,
                result = timeout(Duration::from_secs(15), connect.as_mut()) => result??,
            };
            let mut client = Client::new(socket, config);
            let result = tokio::select! {
                () = cancel.cancelled() => Ok(()),
                result = client.stream(rx, latest) => result,
            };
            client.session = None;
            let _ = timeout(Duration::from_secs(30), async {
                let _ = timeout(
                    Duration::from_secs(8),
                    client.call("Browser.close", json!({})),
                )
                .await;
                drop(client);
                child.wait().await
            })
            .await;
            result
        })
        .await;
        let _ = child.kill().await;
        let status = child.wait().await?;
        #[cfg(test)]
        {
            *self.process.lock() = Some((profile.path().to_owned(), status.success()));
        }
        #[cfg(not(test))]
        let _ = status;
        // Windows may retain handles briefly after the browser process exits.
        for _ in 0..20 {
            if std::fs::remove_dir_all(profile.path()).is_ok() {
                // Disarm TempDir after the successful recursive removal.
                let _ = profile.keep();
                return result;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        profile.close()?;
        result
    }
}

async fn connect_devtools(stderr: tokio::process::ChildStderr) -> Result<Socket> {
    let mut lines = BufReader::new(stderr).lines();
    let mut tail = Vec::new();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if let Some(url) = trimmed.strip_prefix("DevTools listening on ")
            && url.starts_with("ws://127.0.0.1:")
        {
            // Keep draining the pipe for the entire child lifetime.
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            return Ok(connect_async(url).await?.0);
        }
        if !trimmed.is_empty() {
            if tail.len() == 8 {
                tail.remove(0);
            }
            tail.push(trimmed.to_owned());
        }
    }
    if tail.is_empty() {
        Err("Browser exited before announcing its DevTools endpoint".into())
    } else {
        Err(format!(
            "Browser exited before announcing its DevTools endpoint: {}",
            tail.join(" | ")
        )
        .into())
    }
}

pub(super) fn navigation_url(url: &str) -> String {
    let url = url.trim();
    if let Some((metadata, payload)) = url.split_once(',') {
        let lowercase = metadata.to_ascii_lowercase();
        if lowercase.starts_with("data:text/html") && !lowercase.contains(";base64") {
            return format!("{metadata},{}", payload.replace('#', "%23"));
        }
    }
    url.to_owned()
}

pub(super) fn css_script(css: &str) -> String {
    let literal = json!(css);
    format!(
        r#"(() => {{
        const apply = () => {{
            let style = document.getElementById("openmix-custom-css");
            if (!style) {{
                style = document.createElement("style");
                style.id = "openmix-custom-css";
                (document.head || document.documentElement).appendChild(style);
            }}
            style.textContent = {literal};
        }};
        if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", apply, {{once:true}});
        else apply();
    }})()"#
    )
}
pub(super) fn background() -> Value {
    json!({"color":{"r":0,"g":0,"b":0,"a":0}})
}
pub(super) fn mouse(event: Mouse) -> Value {
    match event {
        Mouse::Move { x, y } => json!({"type":"mouseMoved","x":x,"y":y}),
        Mouse::Down {
            x,
            y,
            button,
            click_count,
        }
        | Mouse::Up {
            x,
            y,
            button,
            click_count,
        } => {
            let kind = if matches!(event, Mouse::Down { .. }) {
                "mousePressed"
            } else {
                "mouseReleased"
            };
            json!({"type":kind,"x":x,"y":y,"button":button,"clickCount":click_count})
        }
        Mouse::Wheel {
            x,
            y,
            delta_x,
            delta_y,
        } => json!({"type":"mouseWheel","x":x,"y":y,"deltaX":delta_x,"deltaY":delta_y}),
    }
}
pub(super) fn key(event: &Key) -> Value {
    match event {
        Key::Text { text } => json!({"type":"char","text":text}),
        Key::KeyDown {
            key,
            code,
            modifiers,
        }
        | Key::KeyUp {
            key,
            code,
            modifiers,
        } => {
            let kind = if matches!(event, Key::KeyDown { .. }) {
                "keyDown"
            } else {
                "keyUp"
            };
            json!({"type":kind,"key":key,"code":code,"modifiers":modifiers})
        }
    }
}

struct Client {
    socket: Socket,
    config: WebBrowserConfig,
    session: Option<String>,
    serial: u64,
    script: Option<String>,
    screenshot: Option<u64>,
    pending: Option<Value>,
    last_frame: Instant,
}
impl Client {
    fn new(socket: Socket, config: WebBrowserConfig) -> Self {
        Self {
            socket,
            config,
            session: None,
            serial: 0,
            script: None,
            screenshot: None,
            pending: None,
            last_frame: Instant::now(),
        }
    }
    async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.serial += 1;
        let msg = request(self.serial, self.session.as_deref(), method, params);
        self.socket.send(Message::text(msg.to_string())).await?;
        Ok(self.serial)
    }
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        timeout(Duration::from_secs(10), async {
            loop {
                let mut msg = read_message(&mut self.socket).await?;
                if msg["id"] == id {
                    if !msg["error"].is_null() {
                        return Err(
                            format!("CDP {method} failed: {}", msg["error"]["message"]).into()
                        );
                    }
                    return Ok(msg["result"].take());
                }
                self.event(msg).await?;
            }
        })
        .await?
    }
    fn format(&self) -> Value {
        if self.config.transparent_background {
            json!({"format":"png"})
        } else {
            json!({"format":"jpeg","quality":90})
        }
    }
    async fn capture(&mut self) -> Result<()> {
        self.screenshot = Some(self.send("Page.captureScreenshot", self.format()).await?);
        Ok(())
    }
    async fn event(&mut self, mut msg: Value) -> Result<()> {
        if msg["sessionId"].as_str() != self.session.as_deref() {
            return Ok(());
        }
        let data = match msg["method"].as_str() {
            Some("Page.screencastFrame") => {
                self.send(
                    "Page.screencastFrameAck",
                    json!({"sessionId":msg["params"]["sessionId"]}),
                )
                .await?;
                msg["params"]["data"].take()
            }
            Some("Page.loadEventFired") => {
                self.capture().await?;
                return Ok(());
            }
            Some("Inspector.targetCrashed" | "Inspector.detached") => {
                return Err("Browser target disconnected".into());
            }
            _ if self.screenshot.is_some() && msg["id"].as_u64() == self.screenshot => {
                self.screenshot = None;
                msg["result"]["data"].take()
            }
            _ => return Ok(()),
        };
        if data.is_string() {
            self.pending = Some(data);
            self.last_frame = Instant::now();
        }
        Ok(())
    }
    async fn css(&mut self, css: &str, live: bool) -> Result<()> {
        if let Some(id) = self.script.take() {
            self.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier":id}),
            )
            .await?;
        }
        let script = css_script(css);
        if !css.is_empty() {
            let result = self
                .call(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({"source":script}),
                )
                .await?;
            self.script = Some(
                result["identifier"]
                    .as_str()
                    .ok_or("missing script ID")?
                    .to_owned(),
            );
        }
        if live {
            self.call("Runtime.evaluate", json!({"expression":script}))
                .await?;
        }
        Ok(())
    }
    async fn setup(&mut self) -> Result<()> {
        let target = self
            .call("Target.createTarget", json!({"url":"about:blank"}))
            .await?;
        let attached = self
            .call(
                "Target.attachToTarget",
                json!({"targetId":target["targetId"],"flatten":true}),
            )
            .await?;
        self.session = Some(
            attached["sessionId"]
                .as_str()
                .ok_or("missing session ID")?
                .to_owned(),
        );
        let (width, height) = (self.config.width, self.config.height);
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":false}),
        )
        .await?;
        if self.config.transparent_background {
            self.call("Emulation.setDefaultBackgroundColorOverride", background())
                .await?;
        }
        self.call("Page.enable", json!({})).await?;
        self.call("Runtime.enable", json!({})).await?;
        self.css(&self.config.custom_css.clone(), false).await?;
        self.call(
            "Page.navigate",
            json!({"url":navigation_url(&self.config.url)}),
        )
        .await?;
        let mut options = self.format();
        options["maxWidth"] = json!(width);
        options["maxHeight"] = json!(height);
        options["everyNthFrame"] = json!(1);
        // Edge can acknowledge navigation while the new renderer is still
        // replacing about:blank. Keep servicing load events during activation.
        self.call("Page.bringToFront", json!({})).await?;
        for attempt in 0..=10 {
            match self.call("Page.startScreencast", options.clone()).await {
                Ok(_) => break,
                Err(error)
                    if attempt < 10
                        && error.to_string().contains("Not attached to an active page") =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    async fn command(&mut self, cmd: BrowserCommand) -> Result<()> {
        let (method, params) = match cmd {
            BrowserCommand::Reload => ("Page.reload", json!({"ignoreCache":false})),
            BrowserCommand::Navigate(url) => {
                WebBrowserConfig {
                    url: url.clone(),
                    ..self.config.clone()
                }
                .validate()?;
                ("Page.navigate", json!({"url":navigation_url(&url)}))
            }
            BrowserCommand::SetCustomCss(css) => {
                WebBrowserConfig {
                    custom_css: css.clone(),
                    ..self.config.clone()
                }
                .validate()?;
                return self.css(&css, true).await;
            }
            BrowserCommand::Mouse(event) => ("Input.dispatchMouseEvent", mouse(event)),
            BrowserCommand::Key(event) => ("Input.dispatchKeyEvent", key(&event)),
        };
        self.call(method, params).await?;
        Ok(())
    }
    async fn stream(
        &mut self,
        mut rx: mpsc::Receiver<BrowserCommand>,
        latest: &Latest,
    ) -> Result<()> {
        self.setup().await?;
        let mut pace =
            tokio::time::interval(Duration::from_secs_f64(1. / f64::from(self.config.fps)));
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                msg = read_message(&mut self.socket) => self.event(msg?).await?,
                Some(cmd) = rx.recv() => self.command(cmd).await?,
                _ = pace.tick() => {
                    if let Some(data) = self.pending.take() {
                        let pixels = decode(data.as_str().ok_or("missing frame")?, &self.config)?;
                        *latest.lock() = Ok(Some(pixels));
                    } else if self.last_frame.elapsed() >= Duration::from_secs(1) && self.screenshot.is_none() {
                        self.capture().await?;
                    }
                }
            }
        }
    }
}

pub(super) fn request(id: u64, session: Option<&str>, method: &str, params: Value) -> Value {
    let mut msg = json!({"id": id, "method": method});
    msg["params"] = params;
    if let Some(session) = session {
        msg["sessionId"] = json!(session);
    }
    msg
}

async fn read_message(socket: &mut Socket) -> Result<Value> {
    while let Some(msg) = socket.next().await {
        if let Message::Text(text) = msg? {
            return Ok(serde_json::from_str(&text)?);
        }
    }
    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Browser connection closed").into())
}
fn decode(data: &str, config: &WebBrowserConfig) -> Result<Vec<u8>> {
    let image = image::load_from_memory(&STANDARD.decode(data)?)?;
    let (w, h) = (config.width, config.height);
    if (image.width(), image.height()) == (w, h) {
        return Ok(image.into_rgba8().into_raw());
    }
    let fit = image
        .resize(w, h, image::imageops::FilterType::Triangle)
        .into_rgba8();
    let alpha = if config.transparent_background {
        0
    } else {
        255
    };
    let mut canvas = image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, alpha]));
    image::imageops::replace(
        &mut canvas,
        &fit,
        ((w - fit.width()) / 2).into(),
        ((h - fit.height()) / 2).into(),
    );
    Ok(canvas.into_raw())
}
