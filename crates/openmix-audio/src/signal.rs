use std::f32::consts::PI;

use crate::{AudioEngineConfig, PanLaw, StereoChannelMode};

pub(crate) type Stereo = [f32; 2];

pub(crate) fn sanitize(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-65_536.0, 65_536.0)
    } else {
        0.0
    }
}

pub(crate) fn frames(ms: f32, rate: u32) -> usize {
    (ms * rate as f32 * 0.001).round() as usize
}

pub(crate) fn pole(ms: f32, rate: u32) -> f32 {
    (-1000.0 / (ms * rate as f32)).exp()
}

pub(crate) fn smooth(value: f32, target: f32, alpha: f32) -> f32 {
    if (target - value).abs() < 1e-6 {
        target
    } else {
        target + alpha * (value - target)
    }
}

pub(crate) fn mix(a: Stereo, b: Stereo, wet: f32) -> Stereo {
    if wet == 0.0 {
        a
    } else if wet == 1.0 {
        b
    } else {
        std::array::from_fn(|ch| a[ch] + wet * (b[ch] - a[ch]))
    }
}

pub(crate) fn scale(x: Stereo, gain: f32) -> Stereo {
    x.map(|sample| sample * gain)
}

pub(crate) fn sum(dst: &mut Stereo, src: Stereo, gain: f32) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += s * gain;
    }
}

pub(crate) fn pan(b: f32, law: PanLaw) -> Stereo {
    match law {
        PanLaw::BalanceLinear => [1.0 - b.max(0.0), 1.0 + b.min(0.0)],
        PanLaw::ConstantPower => {
            let (s, c) = ((b + 1.0) * PI * 0.25).sin_cos();
            [c.max(0.0), s]
        }
    }
}

pub(crate) fn stereo_mode([l, r]: Stereo, mode: StereoChannelMode) -> Stereo {
    match mode {
        StereoChannelMode::Stereo => [l, r],
        StereoChannelMode::MonoSum => [f32::midpoint(l, r); 2],
        StereoChannelMode::LeftOnly => [l; 2],
        StereoChannelMode::RightOnly => [r; 2],
        StereoChannelMode::SwapLR => [r, l],
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Gain {
    pub(crate) value: f32,
    pub(crate) target: f32,
    start: f32,
    remaining: usize,
    length: usize,
    cosine: bool,
}

impl Gain {
    pub(crate) const fn new(value: f32) -> Self {
        Self {
            value,
            target: value,
            start: value,
            remaining: 0,
            length: 0,
            cosine: false,
        }
    }
    pub(crate) fn ramp(&mut self, target: f32, length: usize, cosine: bool) {
        if target != self.target {
            self.target = target;
            self.start = self.value;
            self.length = length.max(1);
            self.remaining = self.length;
            self.cosine = cosine;
        }
    }
    pub(crate) fn step(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            let t = 1.0 - self.remaining as f32 / self.length as f32;
            let weight = if self.cosine {
                0.5 - 0.5 * (PI * t).cos()
            } else {
                t
            };
            self.value = if self.remaining == 0 {
                self.target
            } else {
                self.start + (self.target - self.start) * weight
            };
        }
        self.value
    }
    pub(crate) fn follow(&mut self, alpha: f32) -> f32 {
        self.value = smooth(self.value, self.target, alpha);
        self.value
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) rate: u32,
    pub(crate) switch: usize,
    pub(crate) afv: usize,
    pub(crate) alpha: f32,
}

impl From<AudioEngineConfig> for Timing {
    fn from(c: AudioEngineConfig) -> Self {
        Self {
            rate: c.sample_rate,
            switch: frames(c.switch_ramp_ms, c.sample_rate),
            afv: frames(c.afv_fade_ms, c.sample_rate),
            alpha: pole(5.0, c.sample_rate),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Delay {
    ring: Box<[Stereo]>,
    pos: usize,
    from: f32,
    to: f32,
    pending: f32,
    blend: Gain,
    length: usize,
}

impl Delay {
    pub(crate) fn new(c: AudioEngineConfig) -> Self {
        let capacity = (c.sample_rate as usize / 2 + c.block_size + 1).next_power_of_two();
        Self {
            ring: vec![[0.0; 2]; capacity].into_boxed_slice(),
            pos: 0,
            from: 0.0,
            to: 0.0,
            pending: 0.0,
            blend: Gain::new(1.0),
            length: frames(20.0, c.sample_rate),
        }
    }
    pub(crate) fn set(&mut self, samples: f32, initial: bool) {
        self.pending = samples;
        if initial {
            self.from = samples;
            self.to = samples;
        }
    }
    fn tap(&self, delay: f32) -> Stereo {
        let whole = delay as usize;
        let mask = self.ring.len() - 1;
        let index = self.pos.wrapping_sub(whole);
        mix(
            self.ring[index & mask],
            self.ring[index.wrapping_sub(1) & mask],
            delay - whole as f32,
        )
    }
    pub(crate) fn tick(&mut self, x: Stereo) -> Stereo {
        if self.blend.value == 1.0 && self.pending != self.to {
            self.from = self.to;
            self.to = self.pending;
            self.blend = Gain::new(0.0);
            self.blend.ramp(1.0, self.length, false);
        }
        self.ring[self.pos] = x;
        let wet = self.blend.step();
        let y = if wet == 1.0 {
            self.tap(self.to)
        } else {
            mix(self.tap(self.from), self.tap(self.to), wet)
        };
        self.pos = (self.pos + 1) & (self.ring.len() - 1);
        y
    }
}

/// The portable state guards remain active regardless of the host FP mode.
pub(crate) struct DenormalGuard {
    #[cfg(target_arch = "x86_64")]
    previous: u32,
    #[cfg(target_arch = "aarch64")]
    previous: u64,
}

#[allow(unsafe_code)]
impl DenormalGuard {
    pub(crate) fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            let mut previous = 0_u32;
            // SAFETY: Both operands point to live, aligned 32-bit stack values.
            // Only the FTZ and DAZ bits of the current thread's register change.
            unsafe {
                std::arch::asm!("stmxcsr [{ptr}]", ptr=in(reg) &raw mut previous, options(nostack, preserves_flags));
                let current = previous | (1 << 15) | (1 << 6);
                std::arch::asm!("ldmxcsr [{ptr}]", ptr=in(reg) &raw const current, options(nostack, preserves_flags));
            }
            Self { previous }
        }
        #[cfg(target_arch = "aarch64")]
        {
            let previous: u64;
            // SAFETY: Only the current thread's FPCR flush-to-zero bit changes.
            unsafe {
                std::arch::asm!("mrs {fp}, fpcr", fp=out(reg) previous, options(nostack, preserves_flags));
                let current = previous | (1 << 24);
                std::arch::asm!("msr fpcr, {fp}", fp=in(reg) current, options(nostack, preserves_flags));
            }
            Self { previous }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        Self {}
    }
}

#[allow(unsafe_code)]
impl Drop for DenormalGuard {
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: The saved MXCSR value came from this thread and its address is aligned.
        unsafe {
            std::arch::asm!("ldmxcsr [{ptr}]", ptr=in(reg) &raw const self.previous, options(nostack, preserves_flags));
        }
        #[cfg(target_arch = "aarch64")]
        // SAFETY: The saved FPCR value came from this thread and remained valid.
        unsafe {
            std::arch::asm!("msr fpcr, {fp}", fp=in(reg) self.previous, options(nostack, preserves_flags));
        }
    }
}
