use std::time::{Duration, Instant};

use openmix_core::FrameRate;
use serde::{Deserialize, Serialize};

use crate::{ReferenceClock, VideoError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const ZERO: Self = Self { num: 0, den: 1 };
    pub const MICROSECOND_TB: Self = Self {
        num: 1,
        den: 1_000_000,
    };
    pub const NANOSECOND_TB: Self = Self {
        num: 1,
        den: 1_000_000_000,
    };
    pub const MPEG_TS_TB: Self = Self {
        num: 1,
        den: 90_000,
    };

    #[must_use]
    pub fn new(num: i64, den: i64) -> Option<Self> {
        if den <= 0 {
            return None;
        }
        let mut a = i128::from(num).abs();
        let mut b = i128::from(den);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let divisor = i64::try_from(a).ok()?;
        Some(Self {
            num: num / divisor,
            den: den / divisor,
        })
    }

    #[must_use]
    pub const fn frame_period(fps: FrameRate) -> Self {
        Self {
            num: fps.den as i64,
            den: fps.num as i64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RationalTimestamp {
    pub ticks: i64,
    pub timebase: Rational,
}

impl RationalTimestamp {
    #[must_use]
    pub const fn from_micros(ticks: i64) -> Self {
        Self {
            ticks,
            timebase: Rational::MICROSECOND_TB,
        }
    }

    #[must_use]
    pub fn rescale(self, timebase: Rational) -> Self {
        let numerator = i128::from(self.ticks) * i128::from(self.timebase.num);
        let denominator = i128::from(self.timebase.den) * i128::from(timebase.num);
        let scale = i128::from(timebase.den);
        let ticks = if denominator == 0 {
            0
        } else if let Some(scaled) = numerator.checked_mul(scale) {
            clamp_i64(round_even(scaled, denominator))
        } else {
            let sign = numerator.signum() * denominator.signum() * scale.signum();
            let numerator = numerator.unsigned_abs();
            let denominator = denominator.unsigned_abs();
            let scale = scale.unsigned_abs();
            let whole = (numerator / denominator).saturating_mul(scale);
            let mut fraction = 0;
            let mut remainder = 0;
            let part = numerator % denominator;
            for shift in (0..scale.bit_width()).rev() {
                remainder = remainder * 2 + if (scale >> shift) & 1 == 1 { part } else { 0 };
                fraction = fraction * 2 + remainder / denominator;
                remainder %= denominator;
            }
            let magnitude = whole.saturating_add(fraction);
            let rounded = magnitude.saturating_add(u128::from(
                remainder * 2 > denominator || (remainder * 2 == denominator && magnitude % 2 == 1),
            ));
            clamp_i64(i128::try_from(rounded).unwrap_or(i128::MAX) * sign)
        };
        Self { ticks, timebase }
    }

    #[must_use]
    pub fn to_micros(self) -> i64 {
        self.rescale(Rational::MICROSECOND_TB).ticks
    }

    #[must_use]
    pub fn to_nanos(self) -> i128 {
        let product = i128::from(self.ticks) * i128::from(self.timebase.num);
        let denominator = i128::from(self.timebase.den).max(1);
        (product / denominator)
            .saturating_mul(1_000_000_000)
            .saturating_add(product % denominator * 1_000_000_000 / denominator)
    }
}

fn round_even(num: i128, den: i128) -> i128 {
    let whole = num / den;
    let twice = (num % den).unsigned_abs() * 2;
    if twice > den.unsigned_abs() || (twice == den.unsigned_abs() && whole % 2 != 0) {
        whole + num.signum() * den.signum()
    } else {
        whole
    }
}

pub(crate) fn clamp_i64(value: i128) -> i64 {
    i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
}

pub mod frame_rates {
    use openmix_core::FrameRate;
    pub const FPS_23_976: FrameRate = FrameRate {
        num: 24_000,
        den: 1_001,
    };
    pub const FPS_24: FrameRate = FrameRate { num: 24, den: 1 };
    pub const FPS_25: FrameRate = FrameRate { num: 25, den: 1 };
    pub const FPS_29_97: FrameRate = FrameRate {
        num: 30_000,
        den: 1_001,
    };
    pub const FPS_30: FrameRate = FrameRate { num: 30, den: 1 };
    pub const FPS_50: FrameRate = FrameRate { num: 50, den: 1 };
    pub const FPS_59_94: FrameRate = FrameRate {
        num: 60_000,
        den: 1_001,
    };
    pub const FPS_60: FrameRate = FrameRate { num: 60, den: 1 };
    pub const ALL_BROADCAST: [FrameRate; 8] = [
        FPS_23_976, FPS_24, FPS_25, FPS_29_97, FPS_30, FPS_50, FPS_59_94, FPS_60,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockMode {
    #[default]
    RealTime,
    ManualStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockTick {
    pub tick_index: u64,
    pub pts: RationalTimestamp,
    pub dt_us: u64,
    pub missed_ticks: u64,
}

#[derive(Debug)]
pub struct MasterClock {
    epoch: Instant,
    rate: FrameRate,
    mode: ClockMode,
    tick: u64,
    last_us: u64,
}

pub(crate) const fn validate_rate(rate: FrameRate) -> Result<(), VideoError> {
    if rate.num == 0 || rate.den == 0 {
        Err(VideoError::InvalidFrameRate {
            num: rate.num,
            den: rate.den,
        })
    } else {
        Ok(())
    }
}

impl MasterClock {
    #[must_use]
    pub fn new(rate: FrameRate, mode: ClockMode) -> Self {
        Self::try_new(rate, mode).expect("valid production frame rate")
    }

    pub fn try_new(rate: FrameRate, mode: ClockMode) -> Result<Self, VideoError> {
        validate_rate(rate)?;
        Ok(Self {
            epoch: Instant::now(),
            rate,
            mode,
            tick: 0,
            last_us: 0,
        })
    }

    #[must_use]
    pub const fn frame_rate(&self) -> FrameRate {
        self.rate
    }

    #[must_use]
    pub const fn current_tick(&self) -> u64 {
        self.tick
    }

    #[must_use]
    pub fn tick_offset_ns(&self, index: u64) -> u64 {
        let n = u128::from(self.rate.num);
        u64::try_from((u128::from(index) * 1_000_000_000 * u128::from(self.rate.den) + n / 2) / n)
            .unwrap_or(u64::MAX)
    }

    pub fn advance_tick(&mut self) -> ClockTick {
        self.step_to(self.tick.saturating_add(1))
    }

    fn step_to(&mut self, index: u64) -> ClockTick {
        let us = u64::try_from(
            u128::from(index) * 1_000_000 * u128::from(self.rate.den) / u128::from(self.rate.num),
        )
        .unwrap_or(u64::MAX);
        let tick = ClockTick {
            tick_index: index,
            pts: RationalTimestamp {
                ticks: i64::try_from(index).unwrap_or(i64::MAX),
                timebase: Rational::frame_period(self.rate),
            },
            dt_us: us - self.last_us,
            missed_ticks: index.saturating_sub(self.tick).saturating_sub(1),
        };
        self.tick = index;
        self.last_us = us;
        tick
    }

    pub(crate) fn time_until_next(&self) -> Duration {
        Duration::from_nanos(self.tick_offset_ns(self.tick.saturating_add(1)))
            .saturating_sub(self.epoch.elapsed())
    }

    pub(crate) fn step_realtime(&mut self) -> ClockTick {
        let next = self.tick.saturating_add(1);
        let elapsed_ticks = self.epoch.elapsed().as_nanos() * u128::from(self.rate.num)
            / (1_000_000_000 * u128::from(self.rate.den));
        let now = u64::try_from(elapsed_ticks).unwrap_or(u64::MAX);
        self.step_to(if now >= next.saturating_add(2) {
            now
        } else {
            next
        })
    }

    pub fn wait_next_tick(&mut self) -> ClockTick {
        if self.mode == ClockMode::ManualStep {
            return self.advance_tick();
        }
        let spin = Duration::from_micros(1_200);
        let timeout = self.time_until_next();
        if timeout > spin {
            std::thread::sleep(timeout.saturating_sub(spin));
        }
        while !self.time_until_next().is_zero() {
            std::hint::spin_loop();
        }
        self.step_realtime()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    Present,
    Hold,
    Drop,
    Resync,
}

#[derive(Debug, Default)]
pub struct AvSyncController {
    pub resync_events: u64,
    offset_us: i64,
    last_correction: Option<i64>,
}

impl AvSyncController {
    pub fn reanchor(&mut self, video_us: i64, audio_us: i64) {
        self.offset_us = video_us.saturating_sub(audio_us);
        self.last_correction = None;
    }

    pub fn compare(&mut self, video_us: i64, audio_us: i64, frame_period_us: i64) -> SyncAction {
        let delta = video_us
            .saturating_sub(audio_us)
            .saturating_sub(self.offset_us);
        if delta.unsigned_abs() > 250_000 {
            self.resync_events += 1;
            self.reanchor(video_us, audio_us);
            return SyncAction::Resync;
        }
        if delta.unsigned_abs() <= 40_000
            || self
                .last_correction
                .is_some_and(|last| last.abs_diff(audio_us) < frame_period_us.unsigned_abs())
        {
            return SyncAction::Present;
        }
        self.last_correction = Some(audio_us);
        if delta > 0 {
            SyncAction::Hold
        } else {
            SyncAction::Drop
        }
    }

    pub fn against_clock(
        &mut self,
        video_us: i64,
        clock: &dyn ReferenceClock,
        period_us: i64,
    ) -> SyncAction {
        let latency_us = i64::from(clock.output_latency_samples()) * 1_000_000
            / i64::from(clock.sample_rate().max(1));
        self.compare(
            video_us,
            clock.now_pts_us().saturating_sub(latency_us),
            period_us,
        )
    }
}
