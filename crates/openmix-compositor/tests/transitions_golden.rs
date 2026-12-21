mod common;

use openmix_compositor::{CompositorContext, SurfaceTarget};
use openmix_core::{MixId, StingerSlot, TransitionDirection, TransitionDriver, TransitionKind};

use common::{color, config, encode, engine, near, pixel, render, transition};

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[test]
fn transition_endpoints_midpoints_and_manual_reversal() {
    let mut studio = engine();
    let a = color(&mut studio, 1, RED);
    let b = color(&mut studio, 2, BLUE);
    let graphic = color(&mut studio, 3, [0, 255, 0, 128]);
    let mut snapshot = studio.snapshot();
    for slot in StingerSlot::ALL {
        snapshot.transitions.stinger_mut(slot).input_id = Some(graphic);
    }
    let mut ctx = CompositorContext::new_headless(config()).unwrap();
    let mut tick = 0;
    for driver in [TransitionDriver::Auto, TransitionDriver::ManualTBar] {
        for kind in TransitionKind::ALL {
            for (progress, direction) in [
                (0.0, TransitionDirection::Forward),
                (0.5, TransitionDirection::Forward),
                (1.0, TransitionDirection::Forward),
                (0.49, TransitionDirection::Reverse),
            ] {
                let mut active = transition(kind, a, b);
                active.driver = driver;
                active.direction = direction;
                active.progress = progress;
                active.stinger_cut_executed = progress >= 0.5;
                snapshot.mixes[0].active_transition = Some(active);
                tick += 1;
                let frame = render(&mut ctx, tick, &snapshot);
                if progress <= 0.0 || progress >= 1.0 {
                    let expected = if progress <= 0.0 { RED } else { BLUE };
                    assert!(
                        frame.as_chunks::<4>().0.iter().all(|p| *p == expected),
                        "{kind:?} at {progress}"
                    );
                } else if kind.stinger_slot().is_some() {
                    let residual = encode(127.0 / 255.0);
                    let green = encode(128.0 / 255.0);
                    let expected = if progress >= 0.5 {
                        [0, green, residual, 255]
                    } else {
                        [residual, green, 0, 255]
                    };
                    near(pixel(&frame, 64, 10, 10), expected, 2);
                } else if progress >= 0.5 {
                    check_midpoint(kind, &frame);
                }
            }
        }
    }
    snapshot.mixes[0].active_transition = None;
    snapshot.mixes[0].program = Some(a);
    snapshot.mixes[0].preview = Some(b);
    snapshot.mixes[0].fade_to_black.progress = 0.5;
    let frame = render(&mut ctx, tick + 1, &snapshot);
    near(pixel(&frame, 64, 32, 32), [encode(0.5), 0, 0, 255], 2);
    let preview = ctx
        .read_surface_blocking(SurfaceTarget::Preview(MixId::Main))
        .unwrap();
    assert_eq!(pixel(&preview, 64, 32, 32), BLUE);
}

fn check_midpoint(kind: TransitionKind, frame: &[u8]) {
    let (x, y, expected) = match kind {
        TransitionKind::Cut => (10, 10, BLUE),
        TransitionKind::Fade | TransitionKind::Merge | TransitionKind::CrossZoom => {
            (10, 10, [encode(0.5), 0, encode(0.5), 255])
        }
        TransitionKind::Wipe | TransitionKind::Slide => {
            assert_eq!(pixel(frame, 64, 52, 16), RED);
            (10, 16, BLUE)
        }
        TransitionKind::WipeReverse | TransitionKind::SlideReverse => {
            assert_eq!(pixel(frame, 64, 10, 16), RED);
            (52, 16, BLUE)
        }
        TransitionKind::VerticalWipe | TransitionKind::VerticalSlide => {
            assert_eq!(pixel(frame, 64, 16, 52), RED);
            (16, 10, BLUE)
        }
        TransitionKind::Zoom => {
            assert_eq!(pixel(frame, 64, 8, 8), RED);
            (31, 31, BLUE)
        }
        TransitionKind::Fly | TransitionKind::FlyRotate => (16, 32, BLUE),
        TransitionKind::Cube | TransitionKind::CubeZoom => {
            assert_eq!(pixel(frame, 64, 16, 32), RED);
            (48, 32, BLUE)
        }
        _ => unreachable!(),
    };
    near(pixel(frame, 64, x, y), expected, 2);
}
