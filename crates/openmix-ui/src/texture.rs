use std::collections::HashMap;

use egui::TextureId;
use openmix_compositor::{SharedTextureHandle, SurfaceTarget};

/// Registration maintained across frames, keyed by the compositor surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisteredSurface {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub texture_id: TextureId,
}

pub(crate) fn paint_aspect_fitted(ui: &egui::Ui, rect: egui::Rect, surface: RegisteredSurface) {
    #[allow(clippy::cast_precision_loss)]
    let aspect = surface.width.max(1) as f32 / surface.height.max(1) as f32;
    let width = rect.width().min(rect.height() * aspect);
    let image = egui::Rect::from_center_size(rect.center(), egui::vec2(width, width / aspect));
    ui.painter().image(
        surface.texture_id,
        image,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

pub trait TextureRegistry: std::fmt::Debug {
    fn register(&mut self, handle: &SharedTextureHandle) -> TextureId;
    fn update(&mut self, texture_id: TextureId, handle: &SharedTextureHandle);
    fn free(&mut self, texture_id: TextureId);
}

/// Renderer-independent record used to exercise the same cache with synthetic surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceInfo {
    pub target: SurfaceTarget,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
}

impl From<&SharedTextureHandle> for SurfaceInfo {
    fn from(handle: &SharedTextureHandle) -> Self {
        Self {
            target: handle.target,
            generation: handle.generation,
            width: handle.width,
            height: handle.height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureOperation {
    Register(SurfaceInfo),
    Update(TextureId, SurfaceInfo),
    Free(TextureId),
}

#[derive(Debug, Default)]
pub struct MockTextureRegistry {
    next: u64,
    pub operations: Vec<TextureOperation>,
}

impl MockTextureRegistry {
    fn apply(&mut self, operation: TextureOperation) -> Option<TextureId> {
        self.operations.push(operation);
        if matches!(operation, TextureOperation::Register(_)) {
            let id = TextureId::User(self.next);
            self.next += 1;
            Some(id)
        } else {
            None
        }
    }
}

impl TextureRegistry for MockTextureRegistry {
    fn register(&mut self, handle: &SharedTextureHandle) -> TextureId {
        self.apply(TextureOperation::Register(handle.into()))
            .expect("register returns an ID")
    }

    fn update(&mut self, id: TextureId, handle: &SharedTextureHandle) {
        self.apply(TextureOperation::Update(id, handle.into()));
    }

    fn free(&mut self, id: TextureId) {
        self.apply(TextureOperation::Free(id));
    }
}

#[derive(Debug, Default)]
pub struct SurfaceCache {
    registered: HashMap<SurfaceTarget, RegisteredSurface>,
}

impl SurfaceCache {
    #[must_use]
    pub fn get(&self, target: SurfaceTarget) -> Option<RegisteredSurface> {
        self.registered.get(&target).copied()
    }

    pub fn sync(&mut self, handles: &[SharedTextureHandle], registry: &mut impl TextureRegistry) {
        self.retain(
            |target| handles.iter().any(|handle| handle.target == target),
            |id| registry.free(id),
        );
        for handle in handles {
            self.upsert(handle.into(), |old| {
                if let Some(id) = old {
                    registry.update(id, handle);
                    id
                } else {
                    registry.register(handle)
                }
            });
        }
    }

    /// Runs the lifecycle without constructing a GPU texture view.
    pub fn sync_mock(&mut self, surfaces: &[SurfaceInfo], registry: &mut MockTextureRegistry) {
        self.retain(
            |target| surfaces.iter().any(|surface| surface.target == target),
            |id| registry.free(id),
        );
        for &surface in surfaces {
            self.upsert(surface, |old| {
                if let Some(id) = old {
                    registry.apply(TextureOperation::Update(id, surface));
                    id
                } else {
                    registry
                        .apply(TextureOperation::Register(surface))
                        .expect("register returns an ID")
                }
            });
        }
    }

    fn retain(&mut self, present: impl Fn(SurfaceTarget) -> bool, mut free: impl FnMut(TextureId)) {
        self.registered.retain(|&target, entry| {
            let keep = present(target);
            if !keep {
                free(entry.texture_id);
            }
            keep
        });
    }

    fn upsert(
        &mut self,
        surface: SurfaceInfo,
        update: impl FnOnce(Option<TextureId>) -> TextureId,
    ) {
        let old = self.get(surface.target);
        if old.is_some_and(|entry| {
            (entry.generation, entry.width, entry.height)
                == (surface.generation, surface.width, surface.height)
        }) {
            return;
        }
        let texture_id = update(old.map(|entry| entry.texture_id));
        self.registered.insert(
            surface.target,
            RegisteredSurface {
                texture_id,
                generation: surface.generation,
                width: surface.width,
                height: surface.height,
            },
        );
    }
}

/// Registers the compositor's texture views with eframe's renderer without readback.
/// All views must come from the renderer's wgpu device.
#[cfg(feature = "desktop")]
pub struct WgpuTextureRegistry {
    render_state: eframe::egui_wgpu::RenderState,
}

#[cfg(feature = "desktop")]
impl std::fmt::Debug for WgpuTextureRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WgpuTextureRegistry")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "desktop")]
impl WgpuTextureRegistry {
    #[must_use]
    pub fn new(render_state: eframe::egui_wgpu::RenderState) -> Self {
        Self { render_state }
    }
}

#[cfg(feature = "desktop")]
impl TextureRegistry for WgpuTextureRegistry {
    fn register(&mut self, handle: &SharedTextureHandle) -> TextureId {
        self.render_state.renderer.write().register_native_texture(
            &self.render_state.device,
            &handle.view,
            eframe::wgpu::FilterMode::Linear,
        )
    }

    fn update(&mut self, id: TextureId, handle: &SharedTextureHandle) {
        self.render_state
            .renderer
            .write()
            .update_egui_texture_from_wgpu_texture(
                &self.render_state.device,
                &handle.view,
                eframe::wgpu::FilterMode::Linear,
                id,
            );
    }

    fn free(&mut self, id: TextureId) {
        self.render_state.renderer.write().free_texture(&id);
    }
}
