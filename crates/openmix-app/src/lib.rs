#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]
//! Production runtime shared by the OpenMix desktop and headless studio.

mod audio;
mod control;
mod preflight;
mod readback;
mod ui;
mod video;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use openmix_api::{
    ApiConfig, ApiDispatcher, ApiServer, ApiServerHandle, shortcuts::ShortcutEngine,
};
use openmix_compositor::{
    AdapterSelector, CompositorConfig, CompositorContext, CompositorError, ReadbackFormat,
    ReadbackFrame,
};
use openmix_core::{ProductionSettings, StudioStore};
use openmix_video::{CallServerConfig, DataSourceManager, OutputSinkConfig};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub use crate::ui::AppUiBackend;
use crate::{
    control::{Actor, Gateway, initial_state},
    video::{Renderer, VideoBridge},
};

pub type AppError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct AppConfig {
    pub production: ProductionSettings,
    pub api: ApiConfig,
    pub no_api: bool,
    pub preset: Option<PathBuf>,
    pub audio_null: bool,
    pub no_default_inputs: bool,
    pub outputs: OutputSinkConfig,
    /// Use an isolated shared-memory camera transport when running multiple studios.
    pub virtual_camera_namespace: Option<String>,
    /// Runtime-only Call signaling configuration. Credentials are redacted by its Debug impl.
    pub call_server: Option<CallServerConfig>,
}

#[derive(Debug)]
pub struct StudioRuntime {
    backend: Arc<AppUiBackend>,
    shutdown: CancellationToken,
    api: Option<ApiServerHandle>,
    actor: Option<JoinHandle<()>>,
    renderer: Option<JoinHandle<()>>,
    data: Option<JoinHandle<()>>,
}

impl StudioRuntime {
    pub async fn headless(config: AppConfig) -> Result<Self, AppError> {
        Box::pin(Self::start(config, None)).await
    }

    pub async fn with_shared_device(
        config: AppConfig,
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
    ) -> Result<Self, AppError> {
        Box::pin(Self::start(config, Some((device, queue)))).await
    }

    #[expect(clippy::too_many_lines, reason = "runtime subsystem wiring")]
    async fn start(
        config: AppConfig,
        gpu: Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>,
    ) -> Result<Self, AppError> {
        let interactive = gpu.is_some();
        let boot_config = config.clone();
        let (engine, audio, preset_name) = spawn_control_thread("openmix-init", move || {
            let preset = boot_config
                .preset
                .as_deref()
                .map(control::load_preset)
                .transpose()?;
            let (engine, audio) = initial_state(&boot_config, preset.as_ref())?;
            Ok::<_, AppError>((engine, audio, preset.map(|p| p.metadata.name)))
        })?
        .await??;
        let compositor_config =
            compositor_config(&engine.state().production, engine.state().inputs.len());
        let compositor = open_compositor(compositor_config, gpu).await?;

        let shutdown = CancellationToken::new();
        let stop_on_error = shutdown.clone().drop_guard();
        let (gateway, commands) =
            Gateway::new(engine.snapshot(), preset_name, &config, interactive);
        let bridge = Arc::new(VideoBridge::default());
        let midi = Arc::new(openmix_api::shortcuts::NativeMidiBackend::new());
        let osc = Arc::new(openmix_api::shortcuts::UdpOscBackend::new(
            tokio::runtime::Handle::current(),
            shutdown.child_token(),
        ));
        let shortcuts = ShortcutEngine::new(
            ApiDispatcher::new(gateway.clone(), &config.api, shutdown.child_token()),
            &shutdown,
        )
        .with_backends(Some(midi), Some(osc));
        let initial_snap = gateway.store.load_snapshot();
        shortcuts.sync_from_automation(
            &initial_snap.automation,
            initial_snap.session_revision,
            initial_snap.revision,
            true,
        );
        let backend = Arc::new(AppUiBackend::new(
            gateway.clone(),
            bridge.clone(),
            shortcuts.clone(),
            &config,
        ));
        let (render, mut frames) = watch::channel(None);
        let actor = Actor::new(
            engine,
            audio,
            gateway,
            bridge.clone(),
            backend.clone(),
            render,
            &config,
        )?;
        let api = if config.no_api {
            shortcuts.start_background();
            None
        } else {
            Some(
                ApiServer::serve(
                    config.api,
                    backend.gateway.clone(),
                    Some(shortcuts),
                    shutdown.clone(),
                )
                .await?,
            )
        };
        let control_stop = shutdown.clone();
        let executor = tokio::runtime::Handle::current();
        let actor = spawn_control_thread("openmix-control", move || {
            executor.block_on(actor.run(commands, control_stop));
        })?;
        let mut renderer = Renderer::new(compositor, bridge);
        let render_stop = shutdown.clone();
        let render_backend = backend.clone();
        let handle = tokio::runtime::Handle::current();
        let renderer = tokio::task::spawn_blocking(move || {
            while handle.block_on(async {
                tokio::select! {
                    biased;
                    () = render_stop.cancelled() => false,
                    result = frames.changed() => result.is_ok(),
                }
            }) {
                if render_stop.is_cancelled() {
                    break;
                }
                let Some((media_us, stats)) = frames.borrow_and_update().clone() else {
                    continue;
                };
                if let Err(error) = renderer.render(media_us, &render_backend.gateway.store, &stats)
                {
                    tracing::warn!(%error, "Compositor tick failed");
                }
                render_backend.repaint();
            }
        });
        let data = DataSourceManager::spawn(
            backend.gateway.store.clone(),
            backend.gateway.clone(),
            shutdown.child_token(),
        );
        let _ = stop_on_error.disarm();
        Ok(Self {
            backend,
            shutdown,
            api,
            actor: Some(actor),
            renderer: Some(renderer),
            data: Some(data),
        })
    }

    #[must_use]
    pub fn backend(&self) -> &Arc<AppUiBackend> {
        &self.backend
    }

    #[must_use]
    pub fn store(&self) -> &StudioStore {
        &self.backend.gateway.store
    }

    #[must_use]
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.api.as_ref().map(|api| api.http_addr)
    }

    #[must_use]
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.api.as_ref().map(|api| api.tcp_addr)
    }

    #[must_use]
    pub fn latest_readback(&self) -> Option<Arc<ReadbackFrame>> {
        self.backend.video.latest.load_full()
    }

    #[must_use]
    pub fn shutdown_signal(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub async fn shutdown(self) -> Result<(), AppError> {
        self.finish(true).await
    }

    /// A desktop backend error still needs orderly resource shutdown, but must
    /// not retire the unsaved production as a user-approved close.
    pub async fn finish(mut self, deliberate: bool) -> Result<(), AppError> {
        self.backend
            .gateway
            .deliberate_exit
            .store(deliberate, std::sync::atomic::Ordering::Release);
        self.shutdown.cancel();
        let actor = self.actor.take();
        let renderer = self.renderer.take();
        let api = self.api.take();
        let (actor, renderer, data, api) =
            tokio::join!(join(actor), join(renderer), join(self.data.take()), async {
                if let Some(api) = api {
                    api.wait().await?;
                }
                Ok::<(), openmix_api::ApiError>(())
            });
        actor?;
        renderer?;
        data?;
        api?;
        Ok(())
    }
}

impl Drop for StudioRuntime {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn join(task: Option<JoinHandle<()>>) -> Result<(), tokio::task::JoinError> {
    if let Some(task) = task {
        task.await?;
    }
    Ok(())
}

fn spawn_control_thread<T: Send + 'static>(
    name: &str,
    task: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<JoinHandle<T>> {
    // AudioEngine moves the native mixer graph by value when starting or changing sample rate.
    let thread = std::thread::Builder::new()
        .name(name.into())
        .stack_size(8 * 1024 * 1024)
        .spawn(task)?;
    Ok(tokio::task::spawn_blocking(move || {
        thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }))
}

fn preset_format(path: &Path) -> Result<openmix_core::PresetFormat, AppError> {
    use openmix_core::PresetFormat;
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("toml") => Ok(PresetFormat::Toml),
        Some("json") => Ok(PresetFormat::Json),
        _ => Err(std::io::Error::other("Presets require a .json or .toml extension").into()),
    }
}

async fn open_compositor(
    config: CompositorConfig,
    gpu: Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>,
) -> Result<CompositorContext, AppError> {
    let compositor = if let Some((device, queue)) = gpu {
        CompositorContext::from_shared_device(device, queue, config)?
    } else {
        tokio::task::spawn_blocking(move || open_headless_device(config)).await??
    };
    Ok(compositor)
}

fn open_headless_device(config: CompositorConfig) -> Result<CompositorContext, CompositorError> {
    match CompositorContext::new_headless(config.clone()) {
        Err(
            CompositorError::NoSuitableAdapter { .. } | CompositorError::DeviceRequestFailed { .. },
        ) => CompositorContext::new_headless(CompositorConfig {
            adapter_selector: AdapterSelector::SoftwareFallback,
            ..config
        }),
        result => result,
    }
}

fn compositor_config(production: &ProductionSettings, input_count: usize) -> CompositorConfig {
    CompositorConfig {
        width: production.width,
        height: production.height,
        frame_rate: production.frame_rate,
        max_inputs_capacity: input_count.max(CompositorConfig::default().max_inputs_capacity),
        thumbnail_width: production.width.min(320),
        thumbnail_height: production.height.min(180),
        readback_format: Some(readback_format(production)),
        readback_reuse_leased_slots: true,
        ..CompositorConfig::default()
    }
}

fn readback_format(production: &ProductionSettings) -> ReadbackFormat {
    if production.width.is_multiple_of(2) && production.height.is_multiple_of(2) {
        ReadbackFormat::Nv12
    } else {
        ReadbackFormat::Rgba8
    }
}

#[test]
fn compositor_defaults_to_nv12_and_supports_odd_rasters() {
    let mut production = ProductionSettings::default();
    assert_eq!(
        compositor_config(&production, 1).readback_format,
        Some(ReadbackFormat::Nv12)
    );
    production.width += 1;
    assert_eq!(
        compositor_config(&production, 1).readback_format,
        Some(ReadbackFormat::Rgba8)
    );
}
