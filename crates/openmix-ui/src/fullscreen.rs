use crate::i18n::{format, tr};
use openmix_i18n::Message;
use std::sync::{Arc, RwLock};

use egui::{Color32, Context, Key, Sense, Ui, ViewportBuilder, ViewportId};
use openmix_compositor::SurfaceTarget;
use openmix_core::{CoreCommand, FullscreenState, MixId, OutputRoutingSource, StudioSnapshot};

use crate::dialogs::{route_choice, route_name};
use crate::texture::paint_aspect_fitted;
use crate::{RegisteredSurface, StudioApp, SurfaceCache};

/// Native monitor in the same zero-based order as the window system's monitor enumeration.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorDescriptor {
    pub index: usize,
    pub name: String,
    pub width_px: u32,
    pub height_px: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

/// Resolves a connected monitor, or falls back to the automatic target for the output.
#[must_use]
pub fn resolve_monitor_index(
    configured: Option<usize>,
    output_index: u8,
    monitors: &[MonitorDescriptor],
) -> Option<usize> {
    let mut secondary = monitors.iter().filter(|monitor| !monitor.is_primary);
    let auto = secondary.nth(usize::from(output_index == 2));
    configured
        .filter(|&index| index < monitors.len())
        .or(auto.map(|monitor| monitor.index))
        .or_else(|| monitors.first().map(|monitor| monitor.index))
}

pub(crate) fn fullscreen_viewport_id(index: u8) -> ViewportId {
    ViewportId::from_hash_of(("openmix_fullscreen_output", index))
}

/// Wakes active output windows independently of the Studio window.
pub fn request_fullscreen_repaint(ctx: &Context, fullscreen: &FullscreenState) {
    for (index, active) in [(1, fullscreen.active), (2, fullscreen.output_2_active)] {
        if active {
            ctx.request_repaint_of(fullscreen_viewport_id(index));
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct FullscreenViewportState {
    pub(crate) surface: RwLock<Option<RegisteredSurface>>,
}

pub(crate) fn fullscreen_surface(
    surfaces: &SurfaceCache,
    index: u8,
    source: OutputRoutingSource,
) -> Option<RegisteredSurface> {
    let target = match source {
        OutputRoutingSource::VerticalProgram => SurfaceTarget::VerticalProgram,
        OutputRoutingSource::Program => SurfaceTarget::Program(MixId::Main),
        OutputRoutingSource::Preview => SurfaceTarget::Preview(MixId::Main),
        OutputRoutingSource::Multiview => SurfaceTarget::Multiview,
        OutputRoutingSource::Mix(mix) => SurfaceTarget::Program(mix),
        OutputRoutingSource::Input(_) => SurfaceTarget::Fullscreen(index),
    };
    surfaces.get(target)
}

impl StudioApp {
    /// Sets the available OS monitors for the output settings and fullscreen viewports.
    pub fn set_monitors(&mut self, monitors: Vec<MonitorDescriptor>) {
        self.monitors = monitors;
    }

    pub(crate) fn show_fullscreen(&self, ctx: &Context, fullscreen: &FullscreenState) {
        let first = resolve_monitor_index(fullscreen.monitor_1, 1, &self.monitors);
        let second = self.second_monitor(fullscreen.monitor_2, first);
        for ((index, active, source, monitor), state) in [
            (1, fullscreen.active, fullscreen.source_1, first),
            (2, fullscreen.output_2_active, fullscreen.source_2, second),
        ]
        .into_iter()
        .zip(&self.fullscreen_viewports)
        {
            *state.surface.write().expect("fullscreen state poisoned") = active
                .then(|| fullscreen_surface(&self.surfaces, index, source))
                .flatten();
            if !active || ctx.embed_viewports() {
                continue;
            }
            let viewport = fullscreen_viewport_id(index);
            let builder = ViewportBuilder::default()
                .with_title(format(
                    Message::DesktopFullscreenTitle,
                    &[("index", &index.to_string())],
                ))
                .with_decorations(false)
                .with_fullscreen(true);
            let builder = if let Some(monitor) = monitor {
                builder.with_monitor(monitor)
            } else {
                builder
            };
            let state = Arc::clone(state);
            let backend = Arc::clone(&self.backend);
            ctx.show_viewport_deferred(viewport, builder, move |ui, _| {
                let surface = *state.surface.read().expect("fullscreen state poisoned");
                let pressed_close = ui.input(|input| {
                    input.viewport().close_requested() || input.key_pressed(Key::Escape)
                });
                let double_clicked = egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::BLACK))
                    .show(ui, |ui| {
                        let (rect, response) =
                            ui.allocate_exact_size(ui.available_size(), Sense::click());
                        if let Some(surface) = surface {
                            paint_aspect_fitted(ui, rect, surface);
                        }
                        response.double_clicked()
                    })
                    .inner;
                if pressed_close || double_clicked {
                    if let Err(error) = backend.dispatch_core(CoreCommand::SetFullscreen {
                        output_index: index,
                        active: false,
                    }) {
                        tracing::warn!(
                            ?error,
                            output_index = index,
                            "Fullscreen close was not queued"
                        );
                    }
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
            });
        }
        request_fullscreen_repaint(ctx, fullscreen);
    }

    fn second_monitor(&self, configured: Option<usize>, first: Option<usize>) -> Option<usize> {
        let target = resolve_monitor_index(configured, 2, &self.monitors);
        if configured.is_some_and(|index| index < self.monitors.len()) {
            return target;
        }
        if target == first || target == self.monitors.first().map(|monitor| monitor.index) {
            return self
                .monitors
                .iter()
                .find(|monitor| !monitor.is_primary && Some(monitor.index) != first)
                .map(|monitor| monitor.index)
                .or(target);
        }
        target
    }

    pub(crate) fn fullscreen_tooltip(&self, snapshot: &StudioSnapshot) -> String {
        let state = &snapshot.outputs.fullscreen;
        let target = resolve_monitor_index(state.monitor_1, 1, &self.monitors);
        let monitor = self.monitor_selection_name(target);
        format(
            Message::DesktopFullscreenHint,
            &[
                ("monitor", &monitor),
                ("route", &route_name(snapshot, state.source_1)),
            ],
        )
    }

    pub(crate) fn fullscreen_route_controls(
        &mut self,
        ui: &mut Ui,
        snapshot: &StudioSnapshot,
        output_index: u8,
    ) {
        let state = &snapshot.outputs.fullscreen;
        let (original, mut source) = if output_index == 1 {
            (state.monitor_1, state.source_1)
        } else {
            (state.monitor_2, state.source_2)
        };
        let mut monitor_index = original;
        egui::ComboBox::new(
            ("target monitor", output_index),
            tr(Message::DesktopTargetMonitor),
        )
        .selected_text(self.monitor_selection_name(original))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut monitor_index, None, tr(Message::DesktopMonitorAuto));
            for monitor in &self.monitors {
                ui.selectable_value(
                    &mut monitor_index,
                    Some(monitor.index),
                    monitor_name(monitor),
                )
                .on_hover_text(if monitor.name.is_empty() {
                    monitor_name(monitor)
                } else {
                    monitor.name.clone()
                });
            }
        });
        if monitor_index != original {
            self.core(CoreCommand::SetFullscreenMonitor {
                output_index,
                monitor_index,
            });
        }
        if route_choice(ui, tr(Message::DesktopSource), snapshot, &mut source) {
            self.core(CoreCommand::SetFullscreenSource {
                output_index,
                source,
            });
        }
    }

    fn monitor_selection_name(&self, selection: Option<usize>) -> String {
        selection.map_or_else(
            || tr(Message::DesktopMonitorAuto).into(),
            |index| {
                self.monitors.get(index).map_or_else(
                    || {
                        format(
                            Message::DesktopMonitorDisconnected,
                            &[("number", &index.saturating_add(1).to_string())],
                        )
                    },
                    monitor_name,
                )
            },
        )
    }
}

fn monitor_name(monitor: &MonitorDescriptor) -> String {
    let message = if monitor.is_primary {
        Message::DesktopMonitorPrimary
    } else {
        Message::DesktopMonitor
    };
    format(
        message,
        &[
            ("number", &(monitor.index + 1).to_string()),
            ("width", &monitor.width_px.to_string()),
            ("height", &monitor.height_px.to_string()),
        ],
    )
}
