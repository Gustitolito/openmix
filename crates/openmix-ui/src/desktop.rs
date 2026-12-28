//! Native eframe launcher using the same wgpu 31 device and queue as the compositor.

use crate::i18n::{self, Language, tr};
use openmix_i18n::Message;

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use openmix_compositor::SharedTextureHandle;
use openmix_core::FullscreenState;

use crate::{
    FileDialogKind, FileDialogRequest, FileDialogResult, MonitorDescriptor, StudioApp, UiBackend,
    WgpuTextureRegistry,
};

const LANGUAGE_KEY: &str = "openmix.ui.language";
const MONITOR_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

struct DesktopApp {
    studio: StudioApp,
    textures: WgpuTextureRegistry,
    next_monitor_refresh: Instant,
    rendered_fullscreen: FullscreenState,
    rendered_surfaces: Arc<[SharedTextureHandle]>,
}

impl eframe::App for DesktopApp {
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(LANGUAGE_KEY, self.studio.language.stored().to_owned());
        if let Some(updates) = &self.studio.updates {
            updates.save(storage);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let monitors_changed = self.refresh_monitors(ctx, frame);
        let snapshot = self.studio.backend.snapshot();
        let outputs = &snapshot.outputs.fullscreen;
        for (slot, active) in [outputs.active, outputs.output_2_active]
            .into_iter()
            .enumerate()
        {
            let id = crate::fullscreen::fullscreen_viewport_id(if slot == 0 { 1 } else { 2 });
            if !active && !ctx.input(|input| input.raw.viewports.contains_key(&id)) {
                self.studio
                    .backend
                    .fullscreen_closed(slot, snapshot.revision);
            }
        }
        if ctx.input(|input| input.viewport().visible() != Some(true)) {
            let fullscreen = &snapshot.outputs.fullscreen;
            let active = fullscreen.active || fullscreen.output_2_active;
            let was_active =
                self.rendered_fullscreen.active || self.rendered_fullscreen.output_2_active;
            let state_changed = (active || was_active) && *fullscreen != self.rendered_fullscreen;
            let surfaces_changed = active
                && !Arc::ptr_eq(
                    &self.rendered_surfaces,
                    &self.studio.backend.surface_handles(),
                );
            if state_changed || surfaces_changed || (active && monitors_changed) {
                // Root UI owns viewport creation, removal and surface registration even when hidden.
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
                ctx.request_repaint();
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Capture before painting so later producer updates always trigger another pass.
        self.rendered_fullscreen
            .clone_from(&self.studio.backend.snapshot().outputs.fullscreen);
        self.rendered_surfaces = self.studio.backend.surface_handles();
        self.studio.show(ui, &mut self.textures);
    }
}

impl DesktopApp {
    fn refresh_monitors(&mut self, ctx: &egui::Context, frame: &eframe::Frame) -> bool {
        let now = Instant::now();
        if now < self.next_monitor_refresh {
            ctx.request_repaint_after(self.next_monitor_refresh - now);
            return false;
        }
        self.next_monitor_refresh = now + MONITOR_REFRESH_INTERVAL;
        ctx.request_repaint_after(MONITOR_REFRESH_INTERVAL);
        let Some(window) = frame.winit_window() else {
            return false;
        };
        let primary = window.primary_monitor();
        let monitors: Vec<_> = window
            .available_monitors()
            .enumerate()
            .map(|(index, monitor)| {
                let size = monitor.size();
                #[allow(clippy::cast_possible_truncation)]
                let scale_factor = monitor.scale_factor() as f32;
                MonitorDescriptor {
                    index,
                    name: monitor.name().unwrap_or_default(),
                    width_px: size.width,
                    height_px: size.height,
                    scale_factor,
                    is_primary: primary.as_ref() == Some(&monitor),
                }
            })
            .collect();
        let changed = self.studio.monitors != monitors;
        if changed {
            self.studio.set_monitors(monitors);
        }
        changed
    }
}

/// Launch the eframe desktop shell on the main thread.
///
/// Construct the application backend with the render state's device and queue.
/// Submit compositor work from `UiBackend::prepare_frame` or publish completed submissions
/// from the compositor thread so the UI always samples surfaces in queue order.
pub fn launch(
    make_backend: impl FnOnce(
        &eframe::egui_wgpu::RenderState,
    )
        -> Result<Arc<dyn UiBackend>, Box<dyn std::error::Error + Send + Sync>>
    + 'static,
) -> eframe::Result {
    let system_locale = sys_locale::get_locale();
    let mut options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([1024.0, 640.0]),
        ..eframe::NativeOptions::default()
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = if cfg!(target_os = "windows") {
            eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::VULKAN
        } else if cfg!(target_os = "macos") {
            eframe::wgpu::Backends::METAL
        } else {
            eframe::wgpu::Backends::VULKAN
        };
    }
    eframe::run_native(
        "OpenMix",
        options,
        Box::new(move |context| {
            let stored = context
                .storage
                .and_then(|storage| storage.get_string(LANGUAGE_KEY));
            let language = Language::load(system_locale.as_deref(), stored.as_deref());
            let renderer = context.wgpu_render_state.as_ref().ok_or_else(|| {
                std::io::Error::other(language.effective().text(Message::DesktopRendererRequired))
            })?;
            let backend = make_backend(renderer)?;
            let mut studio = StudioApp::new(backend);
            studio.language = language;
            studio.updates = Some(crate::updates::UpdateChecks::new(context.storage));
            Ok(Box::new(DesktopApp {
                studio,
                textures: WgpuTextureRegistry::new(renderer.clone()),
                next_monitor_refresh: Instant::now(),
                rendered_fullscreen: FullscreenState::default(),
                rendered_surfaces: Arc::from([]),
            }))
        }),
    )
}

/// Run a native picker on a dedicated thread. The backend retains the receiver and polls
/// with `try_recv`. The picker wakes the event loop when a result becomes available.
#[must_use]
pub fn spawn_file_dialog(
    request: FileDialogRequest,
    ctx: egui::Context,
) -> mpsc::Receiver<FileDialogResult> {
    spawn_file_dialog_in(request, ctx, None)
}

/// Run a native picker with an optional starting directory.
#[must_use]
pub fn spawn_file_dialog_in(
    request: FileDialogRequest,
    ctx: egui::Context,
    directory: Option<std::path::PathBuf>,
) -> mpsc::Receiver<FileDialogResult> {
    let (sender, receiver) = mpsc::channel();
    let locale = i18n::locale();
    let pseudo = i18n::is_pseudo();
    std::thread::spawn(move || {
        i18n::with_locale(locale, pseudo, || {
            let dialog = rfd::FileDialog::new();
            let dialog = if let Some(directory) = directory {
                dialog.set_directory(directory)
            } else {
                dialog
            };
            let path = match request.kind {
                FileDialogKind::OpenPreset => dialog
                    .add_filter(tr(Message::DesktopPresetFilter), &["json", "toml"])
                    .pick_file(),
                FileDialogKind::SavePresetAs => dialog
                    .add_filter(tr(Message::DesktopPresetFilter), &["json", "toml"])
                    .set_file_name("Untitled.json")
                    .save_file(),
                FileDialogKind::SelectImageFolder
                | FileDialogKind::SelectRecordDirectory
                | FileDialogKind::SelectIsoDirectory
                | FileDialogKind::SelectReplayDirectory
                | FileDialogKind::SelectReplayCameraDirectory { .. }
                | FileDialogKind::RelinkMedia {
                    directory: true, ..
                } => dialog.pick_folder(),
                FileDialogKind::ExportReplayClip { .. } => dialog
                    .add_filter(tr(Message::DesktopReplayFilter), &["mp4", "mkv", "mov"])
                    .set_file_name("Replay.mp4")
                    .save_file(),
                FileDialogKind::SelectTitleTemplate => dialog
                    .add_filter(tr(Message::DesktopSvgFilter), &["svg"])
                    .pick_file(),
                FileDialogKind::SelectTitleImage => dialog
                    .add_filter(
                        tr(Message::DesktopImageFilter),
                        &["png", "jpg", "jpeg", "webp"],
                    )
                    .pick_file(),
                FileDialogKind::SelectDataSourceFile => dialog
                    .add_filter(tr(Message::DesktopDataFilter), &["json", "csv", "tsv"])
                    .pick_file(),
                FileDialogKind::SelectMediaFile
                | FileDialogKind::SelectImageOrFolder
                | FileDialogKind::SelectAudioFile
                | FileDialogKind::SelectCaptionCli
                | FileDialogKind::SelectCaptionModel
                | FileDialogKind::RelinkMedia {
                    directory: false, ..
                } => dialog.pick_file(),
            };
            let _ = sender.send(FileDialogResult {
                request_id: request.request_id,
                kind: request.kind,
                path,
            });
            ctx.request_repaint();
        });
    });
    receiver
}
