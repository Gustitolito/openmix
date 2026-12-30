#![allow(unsafe_code)]
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
#![warn(clippy::undocumented_unsafe_blocks)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::{BLOCK, MASTER, RATE, active_dsp, headless, input_state};
use openmix_audio::{AudioBackend, AudioBusId, AudioChannelParams, AudioCommand, AudioTarget};
use openmix_core::{AudioControlDelta, InputId};

thread_local! {
    static COUNTS:Cell<Option<(usize,usize)>>=const {Cell::new(None)};
}

struct Allocator;

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

// SAFETY: Layout and pointers are forwarded to the system allocator unchanged.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNTS.try_with(|c| {
            if let Some((a, d)) = c.get() {
                c.set(Some((a + 1, d)));
            }
        });
        // SAFETY: The caller supplies a valid layout, which is forwarded unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = COUNTS.try_with(|c| {
            if let Some((a, d)) = c.get() {
                c.set(Some((a, d + 1)));
            }
        });
        // SAFETY: The caller supplies the pointer and layout for this system allocation.
        unsafe {
            System.dealloc(ptr, layout);
        }
    }
}

fn enable_ducking(
    ctl: &mut openmix_audio::AudioController,
    sources: &[openmix_audio::AudioInputProducer],
) {
    ctl.apply_core_delta(AudioControlDelta::DuckingUpdated {
        config: openmix_core::AutoDuckConfig {
            enabled: true,
            rules: vec![openmix_core::AutoDuckRule {
                source: openmix_core::AudioDuckEndpoint::Input(sources[0].input_id()),
                target: openmix_core::AudioDuckEndpoint::Input(sources[1].input_id()),
                threshold_db: -60.0,
                ..Default::default()
            }],
        },
    })
    .unwrap();
}

#[test]
fn rt_zero_alloc_process_block() {
    let (mut ctl, mut driver, _) = headless();
    let mut graph = driver.stop().unwrap();
    let mut sources = Vec::new();
    let mut rack = active_dsp();
    rack.deesser.enabled = true;
    for _ in 0..8 {
        let id = InputId::new();
        ctl.apply_core_delta(AudioControlDelta::InputAdded {
            id,
            state: input_state(),
        })
        .unwrap();
        let producer = ctl.attach_input_stream(id, RATE, 2).unwrap();
        ctl.dispatch(AudioCommand::SetDspChain {
            target: AudioTarget::Input(id),
            rack,
        })
        .unwrap();
        sources.push(producer);
    }
    ctl.dispatch(AudioCommand::SetDspChain {
        target: MASTER,
        rack,
    })
    .unwrap();
    enable_ducking(&mut ctl, &sources);
    let mut caption = ctl.attach_input_sink(sources[0].input_id()).unwrap();
    let (sink, _consumer) = ctl.attach_bus_sink(AudioBusId::Master).unwrap();
    let mut mix_minus: [_; 4] = std::array::from_fn(|i| {
        ctl.attach_mix_minus_tap(AudioBusId::Master, sources[i].input_id())
            .unwrap()
    });
    for i in 0..64 {
        ctl.dispatch(AudioCommand::SetFader {
            target: AudioTarget::Input(sources[i % 8].input_id()),
            value_0_100: 75.0 + (i % 7) as f32,
        })
        .unwrap();
    }
    ctl.dispatch(AudioCommand::SetChannelParams {
        target: AudioTarget::Input(sources[0].input_id()),
        params: AudioChannelParams {
            mute_headphones: true,
            ..AudioChannelParams::default()
        },
    })
    .unwrap();
    let mut left = [0.0; BLOCK];
    let mut right = left;
    let pcm: [f32; BLOCK * 2] = std::array::from_fn(|i| if i / 2 % 8 < 4 { 0.4 } else { -0.4 });
    let mut return_pcm = [0.0; BLOCK * 2];
    let mut total = (0, 0);
    for i in 0..1000 {
        if i == 500 {
            let id = sources[0].input_id();
            sources[0] = ctl.attach_input_stream(id, RATE, 2).unwrap();
            ctl.detach_bus_sink(AudioBusId::Master, sink).unwrap();
            ctl.apply_core_delta(AudioControlDelta::InputRemoved {
                id: sources[7].input_id(),
            })
            .unwrap();
            sources.pop();
        }
        COUNTS.with(|c| c.set(Some((0, 0))));
        for source in &mut sources {
            assert_eq!(source.push_interleaved(&pcm), BLOCK);
        }
        graph.process_block(&mut left, &mut right);
        let (a, d) = COUNTS.with(|c| c.replace(None)).unwrap();
        if i == 10 {
            assert!(
                ctl.export_core_meter_frame().inputs[&sources[1].input_id()].duck_reduction_db
                    < -6.0
            );
        }
        total.0 += a;
        total.1 += d;
        assert!(left.iter().all(|v| v.is_finite()));
        assert_eq!(caption.pop_stereo_interleaved(&mut return_pcm), BLOCK);
        for tap in &mut mix_minus {
            assert_eq!(tap.pop_stereo_interleaved(&mut return_pcm), BLOCK);
            assert!(return_pcm.iter().all(|sample| sample.is_finite()));
        }
    }
    drop(caption);
    ctl.detach_input_sink(sources[0].input_id()).unwrap();
    drop(mix_minus);
    COUNTS.with(|c| c.set(Some((0, 0))));
    graph.process_block(&mut left, &mut right);
    let (a, d) = COUNTS.with(|c| c.replace(None)).unwrap();
    total.0 += a;
    total.1 += d;
    assert_eq!(total, (0, 0));
    assert_eq!(ctl.reclaim_retired(), 8);
}
