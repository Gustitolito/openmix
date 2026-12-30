//! Persisted broadcast audio controls. Numeric limits also apply to bypassed stages.
#![forbid(unsafe_code)]
use crate::{AudioBusId, AudioDspConfig, CoreError, InputId, validate::float_range};
use serde::{Deserialize, Serialize};
use std::f32::consts::FRAC_1_SQRT_2;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CoreHpfSlope {
    #[default]
    Db12PerOct,
    Db24PerOct,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CoreEqBandKind {
    LowShelf,
    Peaking,
    HighShelf,
}
impl CoreEqBandKind {
    #[must_use]
    pub const fn limits(self) -> (f32, f32, f32, f32) {
        match self {
            Self::LowShelf => (20.0, 1000.0, 0.4, 4.0),
            Self::Peaking => (20.0, 20000.0, 0.3, 12.0),
            Self::HighShelf => (1000.0, 20000.0, 0.4, 4.0),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CoreEqBandConfig {
    pub enabled: bool,
    pub kind: CoreEqBandKind,
    pub freq_hz: f32,
    pub q: f32,
    pub gain_db: f32,
}
fn default_bands() -> [CoreEqBandConfig; 5] {
    use CoreEqBandKind::{HighShelf, LowShelf, Peaking};
    [
        (LowShelf, 100.0, FRAC_1_SQRT_2),
        (Peaking, 250.0, 1.0),
        (Peaking, 1000.0, 1.0),
        (Peaking, 4000.0, 1.0),
        (HighShelf, 10000.0, FRAC_1_SQRT_2),
    ]
    .map(|(kind, freq_hz, q)| CoreEqBandConfig {
        enabled: true,
        kind,
        freq_hz,
        q,
        gain_db: 0.0,
    })
}
impl AudioDspConfig {
    #[must_use]
    pub fn effective_eq_bands(&self) -> [CoreEqBandConfig; 5] {
        let mut bands = self.pro.eq_bands;
        if self.pro.is_default() {
            bands[0].gain_db = self.eq_low_gain_db;
            bands[2].gain_db = self.eq_mid_gain_db;
            bands[4].gain_db = self.eq_high_gain_db;
        }
        bands
    }
    pub fn normalize_eq_sync(&mut self, previous: Option<&Self>) {
        let defaults = AudioDspProConfig::default();
        if self.pro == defaults {
            return;
        }
        if previous.is_some_and(|p| p.pro.is_default()) && self.pro.eq_bands == defaults.eq_bands {
            self.pro.eq_bands = Self {
                pro: defaults,
                ..*self
            }
            .effective_eq_bands();
        }
        self.eq_low_gain_db = self.pro.eq_bands[0].gain_db;
        self.eq_mid_gain_db = self.pro.eq_bands[2].gain_db;
        self.eq_high_gain_db = self.pro.eq_bands[4].gain_db;
        let mut rest = self.pro;
        for i in [0, 2, 4] {
            rest.eq_bands[i].gain_db = 0.0;
        }
        if rest == defaults {
            self.pro = defaults;
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioDuckEndpoint {
    Input(InputId),
    Bus(AudioBusId),
}
pub const MAX_DUCK_RULES: usize = 16;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoudnessStandard {
    EbuR128,
    AtscA85,
    Streaming14,
    Podcast16,
    Custom,
}
fn invalid(field: &'static str, detail: &str) -> CoreError {
    CoreError::InvalidParameter {
        field,
        detail: detail.into(),
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeEsserConfig {
    pub enabled: bool,
    pub freq_hz: f32,
    pub q: f32,
    pub threshold_db: f32,
    pub max_reduction_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}
impl Default for DeEsserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            freq_hz: 6500.0,
            q: 2.0,
            threshold_db: -24.0,
            max_reduction_db: 8.0,
            attack_ms: 2.0,
            release_ms: 40.0,
        }
    }
}
impl DeEsserConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        float_range("freq_hz", self.freq_hz, 3000.0, 12000.0)?;
        float_range("q", self.q, 0.5, 8.0)?;
        float_range("threshold_db", self.threshold_db, -60.0, 0.0)?;
        float_range("max_reduction_db", self.max_reduction_db, 0.0, 24.0)?;
        float_range("attack_ms", self.attack_ms, 0.2, 20.0)?;
        float_range("release_ms", self.release_ms, 10.0, 300.0)?;
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioDspProConfig {
    pub eq_bands: [CoreEqBandConfig; 5],
    pub hpf_slope: CoreHpfSlope,
    pub deesser: DeEsserConfig,
    pub comp_auto_makeup: bool,
    pub limiter_true_peak: bool,
    pub gate_hysteresis_db: f32,
    pub gate_attack_ms: f32,
    pub gate_hold_ms: f32,
    pub gate_release_ms: f32,
    pub gate_range_db: f32,
    pub comp_knee_db: f32,
    pub comp_attack_ms: f32,
    pub comp_release_ms: f32,
    pub comp_makeup_db: f32,
    pub limiter_lookahead_ms: f32,
    pub limiter_release_ms: f32,
}
impl Default for AudioDspProConfig {
    fn default() -> Self {
        Self {
            eq_bands: default_bands(),
            hpf_slope: CoreHpfSlope::default(),
            deesser: DeEsserConfig::default(),
            comp_auto_makeup: false,
            limiter_true_peak: true,
            gate_hysteresis_db: 4.0,
            gate_attack_ms: 2.0,
            gate_hold_ms: 50.0,
            gate_release_ms: 150.0,
            gate_range_db: -40.0,
            comp_knee_db: 6.0,
            comp_attack_ms: 10.0,
            comp_release_ms: 120.0,
            comp_makeup_db: 0.0,
            limiter_lookahead_ms: 5.0,
            limiter_release_ms: 80.0,
        }
    }
}
impl AudioDspProConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        self.deesser.validate()?;
        for b in self.eq_bands {
            let (lo, hi, qlo, qhi) = b.kind.limits();
            float_range("eq.freq_hz", b.freq_hz, lo, hi)?;
            float_range("eq.q", b.q, qlo, qhi)?;
            float_range("eq.gain_db", b.gain_db, -18.0, 18.0)?;
        }
        float_range("gate_hysteresis_db", self.gate_hysteresis_db, 0.0, 12.0)?;
        float_range("gate_attack_ms", self.gate_attack_ms, 0.1, 50.0)?;
        float_range("gate_hold_ms", self.gate_hold_ms, 0.0, 1000.0)?;
        float_range("gate_release_ms", self.gate_release_ms, 5.0, 2000.0)?;
        float_range("gate_range_db", self.gate_range_db, -80.0, 0.0)?;
        float_range("comp_knee_db", self.comp_knee_db, 0.0, 24.0)?;
        float_range("comp_attack_ms", self.comp_attack_ms, 0.1, 200.0)?;
        float_range("comp_release_ms", self.comp_release_ms, 10.0, 2000.0)?;
        float_range("comp_makeup_db", self.comp_makeup_db, -12.0, 24.0)?;
        float_range("limiter_lookahead_ms", self.limiter_lookahead_ms, 1.0, 10.0)?;
        float_range("limiter_release_ms", self.limiter_release_ms, 10.0, 500.0)?;
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoDuckRule {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default = "AutoDuckRule::default_enabled")]
    pub enabled: bool,
    pub source: AudioDuckEndpoint,
    pub target: AudioDuckEndpoint,
    #[serde(default = "AutoDuckRule::default_threshold_db")]
    pub threshold_db: f32,
    #[serde(default = "AutoDuckRule::default_duck_amount_db")]
    pub duck_amount_db: f32,
    #[serde(default = "AutoDuckRule::default_attack_ms")]
    pub attack_ms: f32,
    #[serde(default = "AutoDuckRule::default_hold_ms")]
    pub hold_ms: f32,
    #[serde(default = "AutoDuckRule::default_release_ms")]
    pub release_ms: f32,
}
impl Default for AutoDuckRule {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            name: String::new(),
            enabled: true,
            source: AudioDuckEndpoint::Bus(AudioBusId::BusA),
            target: AudioDuckEndpoint::Bus(AudioBusId::Master),
            threshold_db: -32.0,
            duck_amount_db: -12.0,
            attack_ms: 15.0,
            hold_ms: 250.0,
            release_ms: 400.0,
        }
    }
}
impl AutoDuckRule {
    fn default_enabled() -> bool {
        Self::default().enabled
    }
    fn default_threshold_db() -> f32 {
        Self::default().threshold_db
    }
    fn default_duck_amount_db() -> f32 {
        Self::default().duck_amount_db
    }
    fn default_attack_ms() -> f32 {
        Self::default().attack_ms
    }
    fn default_hold_ms() -> f32 {
        Self::default().hold_ms
    }
    fn default_release_ms() -> f32 {
        Self::default().release_ms
    }

    #[must_use]
    pub fn new(source: AudioDuckEndpoint, target: AudioDuckEndpoint) -> Self {
        Self {
            id: Uuid::new_v4(),
            source,
            target,
            ..Self::default()
        }
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.name.chars().count() > 64 || self.source == self.target {
            return Err(invalid("ducking", "invalid name or identical endpoints"));
        }
        float_range("threshold_db", self.threshold_db, -70.0, -6.0)?;
        float_range("duck_amount_db", self.duck_amount_db, -36.0, -1.0)?;
        float_range("attack_ms", self.attack_ms, 1.0, 500.0)?;
        float_range("hold_ms", self.hold_ms, 0.0, 3000.0)?;
        float_range("release_ms", self.release_ms, 20.0, 5000.0)?;
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoudnessTargetConfig {
    pub standard: LoudnessStandard,
    pub target_lufs: f32,
    pub true_peak_ceiling_dbtp: f32,
    pub tolerance_lu: f32,
}
impl Default for LoudnessTargetConfig {
    fn default() -> Self {
        Self {
            standard: LoudnessStandard::Streaming14,
            target_lufs: -14.0,
            true_peak_ceiling_dbtp: -1.0,
            tolerance_lu: 1.5,
        }
    }
}
impl LoudnessTargetConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.standard != LoudnessStandard::Custom && *self != Self::for_standard(self.standard) {
            return Err(invalid(
                "loudness_target",
                "values differ from selected standard",
            ));
        }
        float_range("target_lufs", self.target_lufs, -36.0, -6.0)?;
        float_range(
            "true_peak_ceiling_dbtp",
            self.true_peak_ceiling_dbtp,
            -6.0,
            0.0,
        )?;
        float_range("tolerance_lu", self.tolerance_lu, 0.2, 6.0)?;
        Ok(())
    }
}

impl LoudnessTargetConfig {
    #[must_use]
    pub fn for_standard(standard: LoudnessStandard) -> Self {
        use LoudnessStandard::{AtscA85, Custom, EbuR128, Podcast16, Streaming14};
        let (target_lufs, true_peak_ceiling_dbtp, tolerance_lu) = match standard {
            EbuR128 => (-23.0, -1.0, 1.0),
            AtscA85 => (-24.0, -2.0, 2.0),
            Podcast16 => (-16.0, -1.0, 1.5),
            Streaming14 | Custom => (-14.0, -1.0, 1.5),
        };
        Self {
            standard,
            target_lufs,
            true_peak_ceiling_dbtp,
            tolerance_lu,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoDuckConfig {
    pub enabled: bool,
    pub rules: Vec<AutoDuckRule>,
}
impl AutoDuckConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        !self.enabled && self.rules.is_empty()
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.rules.len() > MAX_DUCK_RULES {
            return Err(invalid("ducking", "too many rules"));
        }
        for (i, r) in self.rules.iter().enumerate() {
            if self.rules[..i].iter().any(|x| x.id == r.id) {
                return Err(invalid("ducking", "duplicate rule id"));
            }
            r.validate()?;
        }
        Ok(())
    }
    pub(crate) fn check_refs(
        &self,
        mut check: impl FnMut(InputId) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        for r in &self.rules {
            for endpoint in [r.source, r.target] {
                if let AudioDuckEndpoint::Input(id) = endpoint {
                    check(id)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioDspPresetKind {
    Flat,
    BroadcastVoice,
    PodcastVocal,
    MusicBed,
    MasterEbuR128,
    MasterStreaming14,
}
impl AudioDspPresetKind {
    #[must_use]
    pub fn to_dsp_config(self) -> AudioDspConfig {
        let mut d = AudioDspConfig {
            hpf_enabled: true,
            hpf_freq_hz: 30.0,
            comp_enabled: true,
            comp_ratio: 2.0,
            limiter_enabled: true,
            ..AudioDspConfig::default()
        };
        let bands = &mut d.pro.eq_bands;
        match self {
            Self::Flat => return AudioDspConfig::default(),
            Self::BroadcastVoice | Self::PodcastVocal => {
                d.pro.hpf_slope = CoreHpfSlope::Db24PerOct;
                d.eq_enabled = true;
                d.gate_enabled = true;
                d.pro.deesser.enabled = true;
                if self == Self::BroadcastVoice {
                    d.hpf_freq_hz = 85.0;
                    bands[3].freq_hz = 3500.0;
                    bands[3].gain_db = 2.5;
                    d.comp_ratio = 3.5;
                    d.pro.comp_auto_makeup = true;
                } else {
                    d.hpf_freq_hz = 75.0;
                    bands[0].freq_hz = 120.0;
                    bands[0].gain_db = 1.5;
                    bands[1].freq_hz = 280.0;
                    bands[1].gain_db = -2.0;
                    bands[4].freq_hz = 8000.0;
                    bands[4].gain_db = 2.0;
                    d.pro.deesser.freq_hz = 6800.0;
                    d.gate_threshold_db = -48.0;
                    d.comp_threshold_db = -20.0;
                    d.comp_ratio = 4.0;
                }
            }
            Self::MusicBed => {
                d.hpf_freq_hz = 35.0;
                d.eq_enabled = true;
                bands[2].freq_hz = 1500.0;
                bands[2].gain_db = -2.0;
                d.comp_threshold_db = -14.0;
                d.limiter_ceiling_db = -1.5;
            }
            Self::MasterEbuR128 => d.comp_threshold_db = -16.0,
            Self::MasterStreaming14 => {
                d.comp_threshold_db = -12.0;
                d.comp_ratio = 2.5;
            }
        }
        d.normalize_eq_sync(None);
        d
    }
}
