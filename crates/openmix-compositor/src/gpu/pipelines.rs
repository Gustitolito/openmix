//! `PipelineCache`: bind group layouts, samplers, and every render pipeline variant.

use std::borrow::Cow;

use crate::error::CompositorError;
use crate::plan::PipelineKind;
use crate::shaders;
use crate::uniforms::HudInstanceRecord;

/// Working linear-light surface format.
pub const LINEAR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Display / readback output format (explicitly sRGB-encoded in the resolve shader).
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Every render pipeline plus shared layouts and samplers.
#[derive(Debug)]
pub struct PipelineCache {
    pub uniform_layout: wgpu::BindGroupLayout,
    pub texture_layout: wgpu::BindGroupLayout,
    pub sampler_linear: wgpu::Sampler,
    pub sampler_nearest: wgpu::Sampler,
    normalize: wgpu::RenderPipeline,
    place: wgpu::RenderPipeline,
    transition: wgpu::RenderPipeline,
    blit: wgpu::RenderPipeline,
    resolve: wgpu::RenderPipeline,
    hud: wgpu::RenderPipeline,
    nv12_luma: wgpu::RenderPipeline,
    nv12_chroma: wgpu::RenderPipeline,
}

const PREMULTIPLIED_OVER: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

const HUD_ATTRIBUTES: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4
];

impl PipelineCache {
    /// Compiles every shader module and pipeline, failing with
    /// [`CompositorError::ShaderValidationFailed`] on any validation error.
    pub fn new(device: &wgpu::Device) -> Result<Self, CompositorError> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let cache = Self::build(device);
        if let Some(error) = pollster::block_on(scope.pop()) {
            tracing::error!(%error, "compositor pipeline validation failed");
            return Err(CompositorError::ShaderValidationFailed {
                stage: "pipeline",
                message: error.to_string(),
            });
        }
        Ok(cache)
    }

    #[allow(clippy::too_many_lines)] // Pipeline descriptors are kept together.
    fn build(device: &wgpu::Device) -> Self {
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("openmix.uniform_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("openmix.texture_layout"),
            entries: &[
                texture_entry(0),
                texture_entry(1),
                texture_entry(2),
                sampler_entry(3),
                sampler_entry(4),
            ],
        });
        let sampler = |label, filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            })
        };
        let sampler_linear = sampler("openmix.clamp_linear", wgpu::FilterMode::Linear);
        let sampler_nearest = sampler("openmix.clamp_nearest", wgpu::FilterMode::Nearest);

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("openmix.pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let module = |label, source: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(source)),
            })
        };
        let normalize_mod = module("openmix.normalize", shaders::NORMALIZE);
        let place_mod = module("openmix.place", shaders::PLACE);
        let transition_mod = module("openmix.transition", shaders::TRANSITION);
        let blit_mod = module("openmix.blit", shaders::BLIT);
        let hud_mod = module("openmix.hud", shaders::HUD);

        let hud_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<HudInstanceRecord>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &HUD_ATTRIBUTES,
        })];
        let pipeline = |label: &str,
                        vs_module: &wgpu::ShaderModule,
                        vs_entry: &str,
                        fs_module: &wgpu::ShaderModule,
                        fs_entry: &str,
                        format: wgpu::TextureFormat,
                        blend: Option<wgpu::BlendState>,
                        buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: vs_module,
                    entry_point: Some(vs_entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: fs_module,
                    entry_point: Some(fs_entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let over = Some(PREMULTIPLIED_OVER);
        Self {
            normalize: pipeline(
                "openmix.normalize",
                &normalize_mod,
                "vs_fullscreen",
                &normalize_mod,
                "fs_normalize",
                LINEAR_FORMAT,
                None,
                &[],
            ),
            place: pipeline(
                "openmix.place",
                &place_mod,
                "vs_place",
                &place_mod,
                "fs_place",
                LINEAR_FORMAT,
                over,
                &[],
            ),
            transition: pipeline(
                "openmix.transition",
                &transition_mod,
                "vs_fullscreen",
                &transition_mod,
                "fs_transition",
                LINEAR_FORMAT,
                over,
                &[],
            ),
            blit: pipeline(
                "openmix.blit",
                &blit_mod,
                "vs_fullscreen",
                &blit_mod,
                "fs_blit",
                LINEAR_FORMAT,
                over,
                &[],
            ),
            resolve: pipeline(
                "openmix.resolve",
                &blit_mod,
                "vs_fullscreen",
                &blit_mod,
                "fs_resolve",
                OUTPUT_FORMAT,
                None,
                &[],
            ),
            hud: pipeline(
                "openmix.hud",
                &hud_mod,
                "vs_hud",
                &hud_mod,
                "fs_hud",
                LINEAR_FORMAT,
                over,
                &hud_buffers,
            ),
            nv12_luma: pipeline(
                "openmix.nv12_luma",
                &blit_mod,
                "vs_fullscreen",
                &blit_mod,
                "fs_nv12_luma",
                wgpu::TextureFormat::R8Unorm,
                None,
                &[],
            ),
            nv12_chroma: pipeline(
                "openmix.nv12_chroma",
                &blit_mod,
                "vs_fullscreen",
                &blit_mod,
                "fs_nv12_chroma",
                wgpu::TextureFormat::Rg8Unorm,
                None,
                &[],
            ),
            uniform_layout,
            texture_layout,
            sampler_linear,
            sampler_nearest,
        }
    }

    /// Pipeline for a planner pipeline kind.
    #[must_use]
    pub fn get(&self, kind: PipelineKind) -> &wgpu::RenderPipeline {
        match kind {
            PipelineKind::Normalize => &self.normalize,
            PipelineKind::Place => &self.place,
            PipelineKind::Transition => &self.transition,
            PipelineKind::Blit => &self.blit,
            PipelineKind::Resolve => &self.resolve,
            PipelineKind::Hud => &self.hud,
            PipelineKind::Nv12Luma => &self.nv12_luma,
            PipelineKind::Nv12Chroma => &self.nv12_chroma,
        }
    }
}

/// Uniform record size bound by each pipeline kind (`size_of::<T>()`).
#[must_use]
pub const fn uniform_size(kind: PipelineKind) -> u64 {
    use crate::uniforms::{
        BlitUniforms, HudUniforms, NormalizeUniforms, PlaceDrawUniforms, TransitionParams,
    };
    (match kind {
        PipelineKind::Normalize => size_of::<NormalizeUniforms>(),
        PipelineKind::Place => size_of::<PlaceDrawUniforms>(),
        PipelineKind::Transition => size_of::<TransitionParams>(),
        PipelineKind::Blit
        | PipelineKind::Resolve
        | PipelineKind::Nv12Luma
        | PipelineKind::Nv12Chroma => size_of::<BlitUniforms>(),
        PipelineKind::Hud => size_of::<HudUniforms>(),
    }) as u64
}

/// Dense index of the uniform record size class (`0..5`).
#[must_use]
pub const fn uniform_class(kind: PipelineKind) -> usize {
    match kind {
        PipelineKind::Normalize => 0,
        PipelineKind::Place => 1,
        PipelineKind::Transition => 2,
        PipelineKind::Blit
        | PipelineKind::Resolve
        | PipelineKind::Nv12Luma
        | PipelineKind::Nv12Chroma => 3,
        PipelineKind::Hud => 4,
    }
}

/// One representative pipeline kind per uniform class.
pub const UNIFORM_CLASSES: [PipelineKind; 5] = [
    PipelineKind::Normalize,
    PipelineKind::Place,
    PipelineKind::Transition,
    PipelineKind::Blit,
    PipelineKind::Hud,
];
