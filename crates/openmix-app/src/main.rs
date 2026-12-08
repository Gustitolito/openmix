#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
//! OpenMix Broadcast Studio executable.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use clap::Parser;
use openmix_api::ApiConfig;
use openmix_app::{AppConfig, AppError, StudioRuntime};
use openmix_ui::UiBackend;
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
            *desktop_studio.lock().expect("desktop runtime") = Some(runtime);
            Ok(backend)
        });
        if let Some(studio) = studio.lock().expect("desktop runtime").take() {
            executor.block_on(studio.shutdown())?;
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
