//! Native eframe launcher using the same wgpu 31 device and queue as the compositor.

use std::sync::{Arc, mpsc};

use crate::{
    FileDialogKind, FileDialogRequest, FileDialogResult, MonitorDescriptor, StudioApp, UiBackend,
    WgpuTextureRegistry, fullscreen::fullscreen_viewport_id,
};

struct DesktopApp {
    studio: StudioApp,
    textures: WgpuTextureRegistry,
}

impl eframe::App for DesktopApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|input| input.viewport().visible() == Some(false)) {
            let snapshot = self.studio.backend.snapshot();
            let fullscreen = &snapshot.outputs.fullscreen;
            let needs_window = ctx.input(|input| {
                [(1, fullscreen.active), (2, fullscreen.output_2_active)]
                    .into_iter()
                    .any(|(index, active)| {
                        active
                            && !input
                                .raw
                                .viewports
                                .contains_key(&fullscreen_viewport_id(index))
                    })
            });
            if needs_window {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
                ctx.request_repaint();
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Some(window) = frame.winit_window() {
            let primary = window.primary_monitor();
            self.studio.set_monitors(
                window
                    .available_monitors()
                    .enumerate()
                    .map(|(index, monitor)| {
                        let size = monitor.size();
                        #[allow(clippy::cast_possible_truncation)]
                        let scale_factor = monitor.scale_factor() as f32;
                        MonitorDescriptor {
                            index,
                            name: monitor
                                .name()
                                .unwrap_or_else(|| format!("Monitor {}", index + 1)),
                            width_px: size.width,
                            height_px: size.height,
                            scale_factor,
                            is_primary: primary.as_ref() == Some(&monitor),
                        }
                    })
                    .collect(),
            );
        }
        self.studio.show(ui, &mut self.textures);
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
    let mut options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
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
            let renderer = context
                .wgpu_render_state
                .as_ref()
                .ok_or_else(|| std::io::Error::other("OpenMix requires a wgpu render state"))?;
            let backend = make_backend(renderer)?;
            Ok(Box::new(DesktopApp {
                studio: StudioApp::new(backend),
                textures: WgpuTextureRegistry::new(renderer.clone()),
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
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let dialog = rfd::FileDialog::new();
        let path = match request.kind {
            FileDialogKind::OpenPreset => dialog
                .add_filter("OpenMix preset", &["json", "toml"])
                .pick_file(),
            FileDialogKind::SavePresetAs => dialog
                .add_filter("OpenMix preset", &["json", "toml"])
                .set_file_name("Untitled.json")
                .save_file(),
            FileDialogKind::SelectImageFolder
            | FileDialogKind::SelectRecordDirectory
            | FileDialogKind::SelectIsoDirectory => dialog.pick_folder(),
            FileDialogKind::SelectMediaFile
            | FileDialogKind::SelectImageOrFolder
            | FileDialogKind::SelectAudioFile => dialog.pick_file(),
        };
        let _ = sender.send(FileDialogResult {
            request_id: request.request_id,
            kind: request.kind,
            path,
        });
        ctx.request_repaint();
    });
    receiver
}
