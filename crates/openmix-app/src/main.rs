#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
//! OpenMix Broadcast Studio executable.

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use clap::Parser;
use openmix_api::{ApiAuthConfig, ApiConfig, AuthMode};
use openmix_app::{AppConfig, AppError, StudioRuntime};
use openmix_ui::UiBackend;
use openmix_video::{CallServerConfig, OutputSinkConfig, StreamEgressProtocol};
use parking_lot::Mutex;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "openmix", about = "OpenMix Broadcast Studio", version)]
struct Cli {
    #[arg(long)]
    headless: bool,
    #[arg(long, default_value = "127.0.0.1:8088")]
    http_bind: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:8099")]
    tcp_bind: SocketAddr,
    #[arg(long)]
    no_api: bool,
    #[arg(long)]
    preset: Option<PathBuf>,
    #[arg(long)]
    preset_dir: Option<PathBuf>,
    #[arg(long)]
    audio_null: bool,
    #[arg(long)]
    no_default_inputs: bool,
    #[arg(long)]
    log_level: Option<String>,
    /// Call signaling base URL. Defaults to `OPENMIX_CALL_SERVER_URL`.
    #[arg(long)]
    call_server_url: Option<String>,
    /// Stream channel 1 destination URL (`srt://`, `rtmp://`, `rtmps://`). Defaults to `OPENMIX_STREAM_URL`.
    #[arg(long)]
    stream_url: Option<String>,
}

fn outputs_config(cli_stream_url: Option<String>) -> Result<OutputSinkConfig, AppError> {
    let mut outputs = OutputSinkConfig::default();
    let Some(raw) = cli_stream_url
        .or_else(|| std::env::var("OPENMIX_STREAM_URL").ok())
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
    else {
        return Ok(outputs);
    };
    let lower = raw.to_ascii_lowercase();
    let protocol = if lower.starts_with("rtmps://") {
        StreamEgressProtocol::Rtmps
    } else if lower.starts_with("rtmp://") {
        StreamEgressProtocol::Rtmp
    } else if lower.starts_with("srt://") {
        if lower.contains("mode=listener") {
            StreamEgressProtocol::SrtListener
        } else if lower.contains("mode=rendezvous") {
            StreamEgressProtocol::SrtRendezvous
        } else {
            StreamEgressProtocol::SrtCaller
        }
    } else {
        return Err("--stream-url must start with srt://, rtmp://, or rtmps://".into());
    };
    outputs.streams[0].enabled = true;
    outputs.streams[0].protocol = protocol;
    outputs.streams[0].url = raw;
    Ok(outputs)
}

fn call_server_config(cli_url: Option<String>) -> Option<CallServerConfig> {
    cli_url
        .or_else(|| std::env::var("OPENMIX_CALL_SERVER_URL").ok())
        .filter(|url| !url.trim().is_empty())
        .map(|server_url| CallServerConfig {
            server_url: server_url.trim().to_owned(),
            host_api_key: std::env::var("OPENMIX_CALL_API_KEY").unwrap_or_default(),
        })
}

fn api_auth(token: Result<String, std::env::VarError>) -> Result<ApiAuthConfig, AppError> {
    let mode = match token {
        Ok(token) if !token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic()) => {
            AuthMode::BearerToken { token }
        }
        Ok(_) => {
            return Err(
                "OPENMIX_API_TOKEN must contain visible ASCII characters without spaces".into(),
            );
        }
        Err(std::env::VarError::NotPresent) => AuthMode::None,
        Err(_) => return Err("OPENMIX_API_TOKEN must be valid ASCII".into()),
    };
    Ok(ApiAuthConfig {
        mode,
        ..ApiAuthConfig::default()
    })
}

fn main() -> Result<(), AppError> {
    let cli = Cli::parse();
    let filter = if let Some(level) = cli.log_level {
        EnvFilter::try_new(level)?
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init()?;
    let config = AppConfig {
        api: ApiConfig {
            auth: api_auth(std::env::var("OPENMIX_API_TOKEN"))?,
            http_bind: cli.http_bind,
            tcp_bind: cli.tcp_bind,
            allow_lan_bind: !cli.http_bind.ip().is_loopback() || !cli.tcp_bind.ip().is_loopback(),
            preset_sandbox_dir: cli.preset_dir,
            ..ApiConfig::default()
        },
        no_api: cli.no_api,
        preset: cli.preset,
        audio_null: cli.audio_null,
        no_default_inputs: cli.no_default_inputs,
        outputs: outputs_config(cli.stream_url)?,
        call_server: call_server_config(cli.call_server_url),
        ..AppConfig::default()
    };
    let executor = Arc::new(tokio::runtime::Runtime::new()?);
    if cli.headless {
        executor.block_on(async {
            let studio = StudioRuntime::headless(config).await?;
            log_endpoints(&studio);
            let signal = wait_for_shutdown().await;
            studio.shutdown().await?;
            signal?;
            Ok(())
        })
    } else {
        let studio = Arc::new(Mutex::new(None));
        let desktop_studio = studio.clone();
        let desktop_executor = executor.clone();
        let result = openmix_ui::desktop::launch(move |render_state| {
            let runtime = desktop_executor.block_on(StudioRuntime::with_shared_device(
                config,
                Arc::new(render_state.device.clone()),
                Arc::new(render_state.queue.clone()),
            ))?;
            log_endpoints(&runtime);
            let backend: Arc<dyn UiBackend> = runtime.backend().clone();
            *desktop_studio.lock() = Some(runtime);
            Ok(backend)
        });
        let studio = studio.lock().take();
        if let Some(studio) = studio {
            executor.block_on(studio.finish(result.is_ok()))?;
        }
        result.map_err(|error| std::io::Error::other(error.to_string()).into())
    }
}

fn log_endpoints(studio: &StudioRuntime) {
    if let (Some(http), Some(tcp)) = (studio.http_addr(), studio.tcp_addr()) {
        tracing::info!(%http, %tcp, "OpenMix API listening");
    }
}

async fn wait_for_shutdown() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_url_configures_channel_one_protocol() {
        let srt = outputs_config(Some("srt://127.0.0.1:19001?mode=caller".into())).unwrap();
        assert!(srt.streams[0].enabled);
        assert_eq!(srt.streams[0].protocol, StreamEgressProtocol::SrtCaller);
        let rtmps = outputs_config(Some("rtmps://live.example/app".into())).unwrap();
        assert!(rtmps.streams[0].enabled);
        assert_eq!(rtmps.streams[0].protocol, StreamEgressProtocol::Rtmps);
        assert!(outputs_config(Some("http://invalid".into())).is_err());
    }
}
