#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
#![allow(dead_code)]

use openmix_compositor::{AdapterSelector, CompositorConfig, CompositorContext, SurfaceTarget};
use openmix_core::{
    ActiveTransition, CoreCommand, InputCategory, InputId, InputSourceConfig, MixId,
    ProductionSettings, StudioEngine, StudioSnapshot, TransitionDirection, TransitionDriver,
    TransitionKind,
};
use uuid::Uuid;

pub fn config() -> CompositorConfig {
    CompositorConfig {
        width: 64,
        height: 64,
        thumbnail_width: 64,
        thumbnail_height: 64,
        adapter_selector: AdapterSelector::SoftwareFallback,
        ..CompositorConfig::default()
    }
}

pub fn engine() -> StudioEngine {
    StudioEngine::new(ProductionSettings::default())
}

pub fn add(studio: &mut StudioEngine, n: u128, source: InputSourceConfig) -> InputId {
    let id = InputId(Uuid::from_u128(n));
    studio
        .apply(CoreCommand::AddInput {
            id: Some(id),
            title: format!("Source {n}"),
            short_title: None,
            category: InputCategory::None,
            source,
            insert_at: None,
            auto_assign_bus: false,
        })
        .unwrap();
    id
}

pub fn color(studio: &mut StudioEngine, n: u128, rgba: [u8; 4]) -> InputId {
    add(studio, n, InputSourceConfig::Color { rgba })
}

pub fn media(studio: &mut StudioEngine, n: u128) -> InputId {
    add(
        studio,
        n,
        InputSourceConfig::VideoFile {
            path: "synthetic.mp4".into(),
        },
    )
}

pub fn transition(kind: TransitionKind, a: InputId, b: InputId) -> ActiveTransition {
    ActiveTransition {
        from: Some(a),
        to: Some(b),
        kind,
        duration_ms: 500,
        progress: 0.5,
        direction: TransitionDirection::Forward,
        driver: TransitionDriver::Auto,
        stinger_cut_executed: false,
    }
}

pub fn render(ctx: &mut CompositorContext, tick: u64, snapshot: &StudioSnapshot) -> Vec<u8> {
    assert!(
        ctx.render_tick(tick, snapshot, &openmix_core::AudioMeterFrame::default())
            .unwrap()
            .submitted
    );
    let bytes = ctx
        .read_surface_blocking(SurfaceTarget::Program(MixId::Main))
        .unwrap();
    assert_eq!(ctx.take_gpu_errors(), Vec::<String>::new());
    bytes
}

pub fn pixel(bytes: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let offset = 4 * (width * y + x);
    bytes[offset..offset + 4].try_into().unwrap()
}

pub fn near(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(a, b)| a.abs_diff(b) <= tolerance),
        "pixel {actual:?}, expected {expected:?} +/- {tolerance}"
    );
}

pub fn encode(linear: f64) -> u8 {
    let v = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Software driver instances are exercised serially within each test executable.
pub fn gpu_lock() -> std::sync::MutexGuard<'static, ()> {
    static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GPU.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
