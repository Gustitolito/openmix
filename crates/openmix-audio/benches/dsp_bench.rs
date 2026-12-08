use criterion::{Criterion, criterion_group, criterion_main};
use openmix_audio::{
    AudioBackend, AudioBusId, AudioCommand, AudioDspRackParams, AudioEngine, AudioEngineConfig,
    AudioTarget, NullClockMode,
};
use openmix_core::InputId;

fn dsp_bench(c: &mut Criterion) {
    let config = AudioEngineConfig::default();
    let (mut ctl, mut driver, _) =
        AudioEngine::new_null(config, NullClockMode::ManualStep).unwrap();
    let mut rack = AudioDspRackParams::default();
    rack.hpf.enabled = true;
    rack.eq_enabled = true;
    for band in &mut rack.eq_bands {
        band.gain_db = 3.0;
    }
    rack.gate.enabled = true;
    rack.compressor.enabled = true;
    rack.limiter.enabled = true;
    let mut sources = Vec::new();
    for _ in 0..8 {
        let id = InputId::new();
        sources.push(ctl.attach_input_stream(id, config.sample_rate, 2).unwrap());
        ctl.dispatch(AudioCommand::SetDspChain {
            target: AudioTarget::Input(id),
            rack,
        })
        .unwrap();
    }
    ctl.dispatch(AudioCommand::SetDspChain {
        target: AudioTarget::Bus(AudioBusId::Master),
        rack,
    })
    .unwrap();
    let mut graph = driver.stop().unwrap();
    let mut left = [0.0; 256];
    let mut right = left;
    let mut pcm = [0.0; 512];
    for (i, frame) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let phase = std::f64::consts::TAU * 5.0 * f64::from(u32::try_from(i).unwrap()) / 256.0;
        #[allow(clippy::cast_possible_truncation)]
        frame.fill((phase.sin() * 0.2) as f32);
    }
    c.bench_function("48 kHz 256 frames, 8 fully processed stereo strips", |b| {
        b.iter_with_setup(
            || {
                for source in &mut sources {
                    assert_eq!(source.push_interleaved(&pcm), 256);
                }
            },
            |()| {
                graph.process_block(&mut left, &mut right);
                std::hint::black_box((&left, &right));
            },
        );
    });
}
criterion_group!(benches, dsp_bench);
criterion_main!(benches);
