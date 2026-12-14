use super::Action;
use openmix_core::{PtzPresetSlot, PtzRuntimeStatus};

#[derive(Debug, Default)]
pub(super) struct VirtualCamera {
    pub status: PtzRuntimeStatus,
    velocity: [f32; 3],
    target: Option<PtzPresetSlot>,
}
impl VirtualCamera {
    pub fn apply(&mut self, action: Action) {
        self.status.connected = true;
        match action {
            Action::Move(v) => {
                self.target = None;
                self.velocity = v;
                self.status.active_preset = None;
                self.status.moving = v.iter().any(|x| *x != 0.);
            }
            Action::Recall(p) => {
                self.velocity = [0.; 3];
                self.status.active_preset = Some(p.slot);
                self.status.moving = true;
                self.target = Some(p);
            }
            Action::Home => {
                self.apply(Action::Recall(PtzPresetSlot::default()));
                self.status.active_preset = None;
            }
            Action::Save(_) | Action::Focus(_) => {}
        }
    }
    pub fn tick(&mut self, dt: f32) {
        let s = &mut self.status;
        if let Some(p) = &self.target {
            let step = p.recall_speed * dt;
            // Move along the line to the target so all axes arrive together.
            let distance = (s.pan - p.pan)
                .abs()
                .max((s.tilt - p.tilt).abs())
                .max((s.zoom - p.zoom).abs());
            if distance > step {
                let fraction = step / distance;
                s.pan += (p.pan - s.pan) * fraction;
                s.tilt += (p.tilt - s.tilt) * fraction;
                s.zoom += (p.zoom - s.zoom) * fraction;
            } else {
                [s.pan, s.tilt, s.zoom] = [p.pan, p.tilt, p.zoom];
                self.target = None;
                s.moving = false;
            }
        } else {
            s.pan = (s.pan + dt * self.velocity[0]).clamp(-1., 1.);
            s.tilt = (s.tilt + dt * self.velocity[1]).clamp(-1., 1.);
            s.zoom = (s.zoom + dt * self.velocity[2]).clamp(0., 1.);
        }
    }
}
