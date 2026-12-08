use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use openmix_compositor::{CompositorConfig, CompositorContext};
use openmix_core::{
    AudioMeterFrame, CoreCommand, InputCategory, InputSourceConfig, ProductionSettings,
    StudioEngine, TestPatternKind,
};

fn compositor_tick(criterion: &mut Criterion) {
    let mut compositor = CompositorContext::new_headless(CompositorConfig::default()).unwrap();
    let mut studio = StudioEngine::new(ProductionSettings::default());
    for pattern in [TestPatternKind::SmpteBars, TestPatternKind::MovingSweep] {
        studio
            .apply(CoreCommand::AddInput {
                id: None,
                title: format!("{pattern:?}"),
                short_title: None,
                category: InputCategory::None,
                source: InputSourceConfig::TestPattern {
                    pattern,
                    animated: true,
                },
                insert_at: None,
                auto_assign_bus: true,
            })
            .unwrap();
    }
    let mut snapshot = studio.snapshot();
    let meters = AudioMeterFrame::default();
    let mut tick = 0;
    criterion.bench_function("1080p60 compositor render and GPU completion", |b| {
        b.iter(|| {
            tick += 1;
            snapshot.clock_us =
                openmix_compositor::deadline_ns(tick, compositor.config().frame_rate) / 1000;
            black_box(compositor.render_tick(tick, &snapshot, &meters).unwrap());
            compositor.wait_idle();
        });
    });
    criterion.bench_function("1080p60 compositor CPU submission", |b| {
        b.iter_custom(|iterations| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iterations {
                tick += 1;
                snapshot.clock_us =
                    openmix_compositor::deadline_ns(tick, compositor.config().frame_rate) / 1000;
                let started = Instant::now();
                black_box(compositor.render_tick(tick, &snapshot, &meters).unwrap());
                elapsed += started.elapsed();
                compositor.wait_idle();
            }
            elapsed
        });
    });
}

criterion_group!(benches, compositor_tick);
criterion_main!(benches);
