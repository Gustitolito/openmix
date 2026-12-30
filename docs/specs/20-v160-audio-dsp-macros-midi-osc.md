# Spec 20 — Broadcast Audio DSP Pro, Multi-Step Macros & Native MIDI/OSC (`v1.6.0`)

**SPEC-20** · Cycle 3 · Milestone [#13](https://github.com/Gustitolito/openmix/milestone/13) · Issues [#43](https://github.com/Gustitolito/openmix/issues/43)–[#44](https://github.com/Gustitolito/openmix/issues/44) · Apache-2.0

This document defines the clean-room functional specification and acceptance criteria for the [v1.6.0 roadmap](../../ROADMAP.md) (*Broadcast Audio DSP Pro, Macros & Native MIDI/OSC*). It is architected for parallel implementation across two cleanly separated engineering tracks:

- **Track A ([#43](https://github.com/Gustitolito/openmix/issues/43)):** Broadcast Audio DSP Pro — Zero-Alloc Sidechain Auto-Ducking, De-Esser, Full 5-Band Parametric EQ & Dynamics Exposure, Broadcast Loudness Targets, Live GR/Duck Metering, Interactive Desktop EQ Curve & Presets, HTTP API v1, Web Controller & Companion.
- **Track B ([#44](https://github.com/Gustitolito/openmix/issues/44)):** Multi-Step Macros, Persisted Triggers & Native MIDI/OSC Control Surfaces — Ordered Multi-Step Macro Engine, `v1`-Additive Automation Persistence, Pure-Rust Native OSC 1.0 UDP Backend, Cross-Platform Native MIDI (`midir`) Backend, Interactive MIDI/OSC Learn & Unified Desktop Automation Studio UI, Web Controller Macro Deck & Companion.

Release completion requires recorded verification evidence on the release candidate across all 3 operating systems (`windows-latest`, `ubuntu-latest`, `macos-15`), cross-model audits (`VERDICT: APPROVED`) on both tracks, plus live local RTX 3080 headless verification.

---

## 1. Scope, Compatibility & Non-Goals

`v1.6.0` elevates OpenMix into an autonomous broadcast-grade audio and hardware-controlled studio while strictly preserving OpenMix's frozen `v1` contracts, zero-allocation real-time hot paths, localization parity, clean-room boundary, `#![forbid(unsafe_code)]`, and live operational safety:

- **Frozen `v1` contracts:**
  - Preserve [preset schema v1](../contracts/preset-v1.schema.json) and [API v1](../contracts/api-v1.md). `PRESET_SCHEMA_VERSION` remains `1` with zero breaking migrations.
  - All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`, JSON and TOML) MUST load with `steps_applied == []`, `normalized_legacy_fields == []`, and round-trip identically through `StudioPreset::from_snapshot(&engine.snapshot()) == preset`, omitting every new default field (`pro`, `ducking`, `loudness_target`, `automation`).
  - All new preset fields MUST use `#[serde(default, skip_serializing_if = "...")]` with TOML-safe representations (no sparse null arrays, no heterogeneous arrays, string keys for maps, and `#[serde(default, skip_serializing_if = "Option::is_none")]` on all optional fields).
  - All existing frozen v1 API function names (`tests/support/function_names_v1.txt`) MUST remain intact.
  - New `/api/v1/version` `capabilities` (exact deterministic merge order appended after `"voice_auto_switch"` in `crates/openmix-api/src/http/mod.rs` and `crates/openmix-api/tests/contract_v1.rs`):
    - Track A: `"broadcast_audio_dsp"`, `"audio_auto_ducking"`
    - Track B: `"macros"`, `"native_osc"`, `"native_midi"`
- **Deterministic core & zero-allocation real-time paths:**
  - `openmix-core` (`StudioEngine`) remains the single writer of studio configuration state; audio RT callbacks (`openmix-audio`) and compositor ticks (`openmix-compositor`) MUST perform **zero heap allocations**, **zero mutex locks**, and **zero blocking I/O**.
  - `AudioDspConfig` remains `Copy` so DSP updates traverse the RT SPSC ring without heap ownership or RT drops.
  - Sidechain Auto-Ducking uses fixed-size RT storage (`MAX_DUCK_RULES = 16`) updated atomically via incremental `Copy` commands (`RtAudioCommand::DuckingEnabled` + `RtAudioCommand::DuckRuleSet`) committed in a single `AudioController::commit()` chunk so `Command` enum size stays compact.
  - OSC UDP I/O, MIDI port polling/callbacks, and Macro step execution timers run exclusively off the audio RT and compositor threads.
- **Clean-Room, Licensing & Security:**
  - Follow [CLEAN_ROOM_POLICY.md](../CLEAN_ROOM_POLICY.md). All new Rust code in workspace crates is 100% clean-room Apache-2.0 and preserves `#![forbid(unsafe_code)]` (also add `#![forbid(unsafe_code)]` to `crates/openmix-audio/src/dsp.rs`).
  - Pure-Rust OSC 1.0 packet codec + UDP server/client lives directly inside `openmix-api` with `#![forbid(unsafe_code)]` (no external unsafe C libraries).
  - Native MIDI I/O uses `midir` (MIT-licensed, WinMM on Windows, ALSA on Linux where `libasound2-dev` is already installed in CI, CoreMIDI on macOS) behind an optional Cargo feature `midi-backend` in `openmix-api` enabled by default in `openmix-app`, with graceful zero-crash degradation when no MIDI hardware or OS sequencer is present. Add `cargo clippy -p openmix-api --all-targets --features midi-backend -- -D warnings` to `.github/workflows/ci.yml`.
  - **Network & Execution Safety:**
    - OSC UDP server defaults to `osc_enabled = false`, `osc_listen_host = "127.0.0.1"`, `osc_listen_port = 9000`, `allow_remote_osc = false`.
    - `osc_listen_host` and `OscOut.target_addr` MUST be parsed as IP literals (`IpAddr` / `SocketAddr`, NEVER performing DNS lookups). Canonicalize via `ip.to_canonical()` before checking `is_loopback()`, and reject unspecified (`0.0.0.0`, `::`), multicast, broadcast, and non-loopback addresses whenever `allow_remote_osc == false`.
    - Prevent UDP self-loop amplification: `send_osc` MUST refuse/skip transmitting to the currently bound local OSC listen `(canonical_ip, port)`.
    - Inbound OSC UDP datagrams larger than `4096` bytes are dropped before parsing; the decoder MUST reject non-UTF-8 strings, non-4-byte-aligned buffers/lengths, overflowing bundle element lengths, bundle depth `> 4`, and non-finite `,f` values (`NaN`/`±Inf`) without panicking.
    - Rate limiting: keep `InputEvent` at the existing `5 per 10 s` anti-loop limiter, and add a dedicated inbound MIDI/OSC token-bucket limiter (`120 msgs/sec`, burst `64` per source/rule) so continuous MIDI CC/PitchBend and OSC faders remain butter-smooth while flooding bursts are safely bounded.
    - Macro execution enforces hard safety bounds (`MAX_MACROS = 128`, `MAX_MACRO_STEPS = 64`, `MAX_MACRO_CALL_DEPTH = 4`, `MAX_CONCURRENT_MACRO_RUNS = 16`, `Wait` step `0..=60_000 ms`, `Function` `duration_ms` `0..=30_000 ms`).
  - **Crash Recovery Safety (`openmix-recovery`):**
    - On crash-recovery sanitization (`crates/openmix-recovery/src/sanitize.rs`), BOTH `preset.audio.ducking.enabled = false` AND `preset.automation.midi_osc.{osc_enabled, midi_enabled, allow_remote_osc} = false` MUST be enforced; reset `osc_listen_host = "127.0.0.1"`, clear `midi_input_device`/`midi_output_device`, drop any `OscOut` activator whose canonical target IP is not loopback, and scrub every user-authored string via `scrub()` (`audio.ducking.rules[*].name`, `automation.macros[*].{name, description, steps[*].label, steps[*].value, steps[*].selected_name}`, `automation.shortcuts[*].{title, action.value, action.selected_name, midi.device, osc.address}`, `automation.activators[*].{midi.device, osc.address}`). Ensure the sanitized preset passes `StudioPreset::validate()` cleanly so `decode()` succeeds.
- **Localization & Live UI Safety:**
  - All new Desktop and Web UI strings live in `openmix-i18n` (`en`, `pt-BR`, `es`) with strict key/placeholder parity, bundled OFL Latin glyph coverage, and dynamic strict SHA-256 Web Controller CSP (`crates/openmix-api/src/http/controller.rs` computes inline `<script>` and `<style>` hashes at runtime via `LazyLock`; keep inline scripts/styles self-contained with zero external URLs or `unsafe-inline`).
  - All Web Controller changes pass the 12-layout responsive check (`en`/`pt-BR`/`es` × `320/375/768/1366 px`) with zero horizontal overflow.
- **Explicit Non-Goals:**
  - Do not load third-party VST3/AU/CLAP binary audio plugins in `v1.6.0` (keeps `openmix-audio` crash-isolated, cross-OS, and `#![forbid(unsafe_code)]`).
  - Do not implement an arbitrary Turing-complete scripting language (Lua/JS/Python) in Macros; Macros are deterministic, declarative, schema-validated step lists over OpenMix's typed function catalog.

---

## 2. Track A — Broadcast Audio DSP Pro (#43)

### 2.1 Core Data Model, Validation, Presets, Undo/Redo & `v1` Persistence (`openmix-core`)

Keep new core audio DSP types cleanly isolated in `crates/openmix-core/src/audio_dsp.rs` (re-exported from `openmix-core`) and command handlers in `crates/openmix-core/src/engine/audio.rs` to minimize merge conflicts with Track B.

1. **Additive Extended DSP on `AudioDspConfig` (strictly `Copy`, range-aligned with `openmix-audio` & `v1`-compatible):**
   - Preserve ALL 13 existing fields on `AudioDspConfig` unchanged (`hpf_enabled`, `hpf_freq_hz`, `eq_enabled`, `eq_low_gain_db`, `eq_mid_gain_db`, `eq_high_gain_db`, `gate_enabled`, `gate_threshold_db`, `comp_enabled`, `comp_threshold_db`, `comp_ratio`, `limiter_enabled`, `limiter_ceiling_db`).
   - Add one additive field to `AudioDspConfig`:
     ```rust
     #[serde(default, skip_serializing_if = "AudioDspProConfig::is_default")]
     pub pro: AudioDspProConfig,
     ```
   - **`AudioDspProConfig`** (`#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`) — **ALL numeric ranges MUST match `openmix-audio/src/control.rs::validate_dsp` identically** (enforce with a shared cross-crate contract test so `openmix-core` never accepts a value that `openmix-audio` rejects!):
     - `pub hpf_slope: CoreHpfSlope` (`Db12PerOct` default | `Db24PerOct`)
     - `pub eq_bands: [CoreEqBandConfig; 5]` — defaults matching `openmix-audio/src/dsp.rs` (using `std::f32::consts::FRAC_1_SQRT_2`):
       - Band 0: `LowShelf`, `100.0 Hz`, `Q = FRAC_1_SQRT_2`, `gain_db = 0.0`, `enabled = true`
       - Band 1: `Peaking`, `250.0 Hz`, `Q = 1.0`, `gain_db = 0.0`, `enabled = true`
       - Band 2: `Peaking`, `1000.0 Hz`, `Q = 1.0`, `gain_db = 0.0`, `enabled = true`
       - Band 3: `Peaking`, `4000.0 Hz`, `Q = 1.0`, `gain_db = 0.0`, `enabled = true`
       - Band 4: `HighShelf`, `10000.0 Hz`, `Q = FRAC_1_SQRT_2`, `gain_db = 0.0`, `enabled = true`
       - **Per-kind validation (exact match with `openmix-audio::validate_dsp`):**
         - `LowShelf`: `freq_hz` finite `20.0..=1000.0`, `q` finite `0.4..=4.0`, `gain_db` finite `-18.0..=18.0`
         - `Peaking`: `freq_hz` finite `20.0..=20_000.0`, `q` finite `0.3..=12.0`, `gain_db` finite `-18.0..=18.0`
         - `HighShelf`: `freq_hz` finite `1000.0..=20_000.0`, `q` finite `0.4..=4.0`, `gain_db` finite `-18.0..=18.0`
       - **Legacy 3-band EQ synchronization & non-clobbering invariant:**
         - `AudioDspConfig::effective_eq_bands(&self) -> [CoreEqBandConfig; 5]`: when `self.pro.is_default()`, overlays `eq_low_gain_db` onto band 0, `eq_mid_gain_db` onto band 2, and `eq_high_gain_db` onto band 4; otherwise returns `self.pro.eq_bands`.
         - `AudioDspConfig::normalize_eq_sync(&mut self, previous: Option<&AudioDspConfig>)`:
           - If `previous` had `pro.is_default()` and the new config has `!self.pro.is_default()` AND `self.pro.eq_bands` still equals `AudioDspProConfig::default().eq_bands` while legacy `eq_{low,mid,high}_gain_db` are non-zero, hydrate `self.pro.eq_bands[0/2/4].gain_db` from the legacy gains first so toggling `hpf_slope` or `deesser.enabled` never snaps a legacy 3-band EQ back to `0 dB`!
           - Whenever `!self.pro.is_default()`, mirror `self.pro.eq_bands[0/2/4].gain_db` into `eq_{low,mid,high}_gain_db` so legacy API readers stay accurate.
           - If `self.pro` differs from `AudioDspProConfig::default()` **only** in `eq_bands[0/2/4].gain_db` (and those match `eq_{low,mid,high}_gain_db`), collapse `self.pro = AudioDspProConfig::default()` so legacy 3-band presets omit `pro` cleanly on save!
     - `pub gate_hysteresis_db: f32` (default `4.0`, `0.0..=12.0`)
     - `pub gate_attack_ms: f32` (default `2.0`, `0.1..=50.0`)
     - `pub gate_hold_ms: f32` (default `50.0`, `0.0..=1000.0`)
     - `pub gate_release_ms: f32` (default `150.0`, `5.0..=2000.0`)
     - `pub gate_range_db: f32` (default `-40.0`, `-80.0..=0.0`)
     - `pub comp_knee_db: f32` (default `6.0`, `0.0..=24.0`)
     - `pub comp_attack_ms: f32` (default `10.0`, `0.1..=200.0`)
     - `pub comp_release_ms: f32` (default `120.0`, `10.0..=2000.0`)
     - `pub comp_makeup_db: f32` (default `0.0`, `-12.0..=24.0` — matches `openmix-audio::validate_dsp`)
     - `pub comp_auto_makeup: bool` (default `false`)
     - `pub deesser: DeEsserConfig` (`Copy`):
       - `pub enabled: bool` (default `false`)
       - `pub freq_hz: f32` (default `6500.0`, `3000.0..=12000.0`)
       - `pub q: f32` (default `2.0`, `0.5..=8.0`)
       - `pub threshold_db: f32` (default `-24.0`, `-60.0..=0.0`)
       - `pub max_reduction_db: f32` (default `8.0`, `0.0..=24.0`)
       - `pub attack_ms: f32` (default `2.0`, `0.2..=20.0`)
       - `pub release_ms: f32` (default `40.0`, `10.0..=300.0`)
     - `pub limiter_lookahead_ms: f32` (default `5.0`, `1.0..=10.0` — matches `openmix-audio::validate_dsp` and `Limiter` 12-tap True-Peak FIR margin)
     - `pub limiter_release_ms: f32` (default `80.0`, `10.0..=500.0` — matches `openmix-audio::validate_dsp`)
     - `pub limiter_true_peak: bool` (default `true`)
   - **`AudioDspPresetKind`** (built-in 1-click Broadcast DSP Presets):
     - `Flat` (resets to `AudioDspConfig::default()`)
     - `BroadcastVoice` (HPF 85 Hz 24 dB/oct, presence +2.5 dB @ 3.5 kHz, De-Esser @ 6.5 kHz, Gate -45 dB, Comp -18 dB 3.5:1 soft knee + auto-makeup, Limiter -1.0 dBTP)
     - `PodcastVocal` (HPF 75 Hz 24 dB/oct, warm low shelf +1.5 dB @ 120 Hz, mud cut -2.0 dB @ 280 Hz, air +2.0 dB @ 8 kHz, De-Esser @ 6.8 kHz, Gate -48 dB, Comp -20 dB 4:1, Limiter -1.0 dBTP)
     - `MusicBed` (HPF 35 Hz 12 dB/oct, mid scoop -2.0 dB @ 1.5 kHz for voice clarity, gentle glue Comp -14 dB 2:1, Limiter -1.5 dBTP)
     - `MasterEbuR128` (HPF 30 Hz 12 dB/oct, gentle Master Comp -16 dB 2:1, True-Peak Limiter -1.0 dBTP)
     - `MasterStreaming14` (HPF 30 Hz 12 dB/oct, Master Comp -12 dB 2.5:1, True-Peak Limiter -1.0 dBTP)
     - `AudioDspPresetKind::to_dsp_config(self) -> AudioDspConfig` produces a canonical, validated `AudioDspConfig` with legacy EQ mirrors synchronized.

2. **Sidechain Auto-Ducking (`AutoDuckConfig` on `AudioControlState`):**
   - `pub const MAX_DUCK_RULES: usize = 16;`
   - **`AudioDuckEndpoint`** (`#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]`):
     - `Input(InputId)`
     - `Bus(AudioBusId)`
   - **`AutoDuckRule`** (`#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]`):
     - `pub id: Uuid`
     - `pub name: String` (`<= 64` chars)
     - `pub enabled: bool` (default `true`)
     - `pub source: AudioDuckEndpoint` (sidechain key signal; e.g., Host Mic `Input(id)` or Voice `Bus(BusA)`)
     - `pub target: AudioDuckEndpoint` (signal to duck; validated `source != target`!)
     - `pub threshold_db: f32` (default `-32.0`, `-70.0..=-6.0`)
     - `pub duck_amount_db: f32` (default `-12.0`, `-36.0..=-1.0`)
     - `pub attack_ms: f32` (default `15.0`, `1.0..=500.0`)
     - `pub hold_ms: f32` (default `250.0`, `0.0..=3000.0`)
     - `pub release_ms: f32` (default `400.0`, `20.0..=5000.0`)
   - **`AutoDuckConfig`** (`#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub enabled: bool` (default `false`)
     - `pub rules: Vec<AutoDuckRule>` (validated `len <= MAX_DUCK_RULES`, unique `id`s, `source != target`, finite ranges, and in `preset::check_input_refs` / `SetAudioDuckingConfig` every `Input(id)` MUST exist in rack).
     - `AutoDuckConfig::is_default(&self) -> bool` returns `!self.enabled && self.rules.is_empty()`.
   - Removing an input (`crates/openmix-core/src/engine/rack.rs`) automatically prunes any `AutoDuckRule` whose `source` or `target` references the removed `InputId` and emits `AudioControlDelta::DuckingUpdated` + `StudioEventKind::AudioDuckingUpdated`.

3. **Broadcast Loudness Target (`LoudnessTargetConfig` on `AudioControlState`):**
   - **`LoudnessStandard`**: `EbuR128` (`-23.0 LUFS`, `-1.0 dBTP`, `±1.0 LU`), `AtscA85` (`-24.0 LUFS`, `-2.0 dBTP`, `±2.0 LU`), `Streaming14` (`-14.0 LUFS`, `-1.0 dBTP`, `±1.5 LU`, default), `Podcast16` (`-16.0 LUFS`, `-1.0 dBTP`, `±1.5 LU`), `Custom`.
   - **`LoudnessTargetConfig`** (`#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `pub standard: LoudnessStandard` (default `Streaming14`)
     - `pub target_lufs: f32` (default `-14.0`, `-36.0..=-6.0`)
     - `pub true_peak_ceiling_dbtp: f32` (default `-1.0`, `-6.0..=0.0`)
     - `pub tolerance_lu: f32` (default `1.5`, `0.2..=6.0`)
     - Validation: when `standard != LoudnessStandard::Custom`, numeric fields MUST match the canonical values of `standard` (provide helper `LoudnessTargetConfig::for_standard(standard)` so UI/API can select standards cleanly without drift).
     - `LoudnessTargetConfig::is_default(&self) -> bool` returns `*self == Self::default()`.
   - Add to `AudioControlState`:
     ```rust
     #[serde(default, skip_serializing_if = "AutoDuckConfig::is_default")]
     pub ducking: AutoDuckConfig,
     #[serde(default, skip_serializing_if = "LoudnessTargetConfig::is_default")]
     pub loudness_target: LoudnessTargetConfig,
     ```

4. **Additive Live Metering Telemetry (`StereoMeterReading`):**
   - Add two additive wire fields to `StereoMeterReading` (default `0.0`, runtime-only telemetry, never persisted in presets):
     - `#[serde(default)] pub gain_reduction_db: f32` (`<= 0.0`, additive `deesser_gr_db + comp_gr_db + lim_gr_db`)
     - `#[serde(default)] pub duck_reduction_db: f32` (`<= 0.0`, active sidechain auto-ducking attenuation in dB)

5. **Core Commands, Deltas, Events, Validation, Float Canonicalization & Undo/Redo:**
   - `CoreCommand` additive variants (all added to `config_history_action()` in `crates/openmix-core/src/engine/history.rs`):
     - `SetAudioDuckingConfig { config: AutoDuckConfig }`
     - `SetAudioDuckingEnabled { enabled: bool }`
     - `SetLoudnessTarget { target: LoudnessTargetConfig }`
     - `ApplyInputAudioDspPreset { id: InputId, preset: AudioDspPresetKind }`
     - `ApplyBusAudioDspPreset { bus: AudioBusId, preset: AudioDspPresetKind }`
   - `AudioControlDelta` additive variant:
     - `DuckingUpdated { config: AutoDuckConfig }`
     - Add `pub ducking: AutoDuckConfig` to `AudioFullSyncPayload` (constructed in `crates/openmix-core/src/engine/mod.rs` and consumed in `crates/openmix-audio/src/control.rs`).
   - `StudioEventKind` additive variants:
     - `AudioDuckingUpdated`
     - `LoudnessTargetUpdated`
   - Update `crates/openmix-core/src/preset.rs`:
     - Canonicalize every new `f32` field in `visit_floats` (`AudioDspProConfig`, `AutoDuckConfig`, `LoudnessTargetConfig`).
     - Validate `audio.ducking` input references in `check_input_refs` and global constraints in `check_globals` (including `audio.loudness_target.validate()`).
   - Update `crates/openmix-core/src/engine/history.rs`: emit `AudioDuckingUpdated` and `LoudnessTargetUpdated` in `apply_config_history()` whenever `audio.ducking` or `audio.loudness_target` changed during Undo/Redo (`AudioControlDelta::FullSync` already syncs RT audio).
   - Update `docs/contracts/preset-v1.schema.json` additively and extend `crates/openmix-core/tests/preset_contract_v1.rs` to test non-default `pro` DSP, `ducking`, and `loudness_target` round-trips while keeping all 5 legacy goldens untouched.

---

### 2.2 Zero-Allocation Real-Time Audio DSP Engine (`openmix-audio`)

1. **Full `AudioDspProConfig` Mapping & `DeEsser` (`crates/openmix-audio/src/dsp.rs` & `control.rs`):**
   - Add `#![forbid(unsafe_code)]` to `crates/openmix-audio/src/dsp.rs`.
   - Map EVERY field of `AudioDspConfig` + `AudioDspProConfig` into `AudioDspRackParams` in `From<AudioDspConfig>` and `AudioDspRackParams::merge_core(old, new)` (comparing `old` vs `new` per field on `pro` too, using `effective_eq_bands()` so legacy edits and direct `SetDspChain` tweaks coexist cleanly).
   - Add **`DeEsser`** processor inside `Rack` (signal chain order: HPF → 5-Band EQ → **De-Esser** → Noise Gate → Compressor → True-Peak Limiter):
     - Sidechain filter: **constant 0 dB peak gain** RBJ 2nd-order band-pass biquad (`b0 = alpha`, `b1 = 0`, `b2 = -alpha`, normalized by `1 + alpha`) with smooth coefficient interpolation (reusing `FilterStage`-style ramping for click-free frequency/Q changes).
     - Peak envelope follower with `attack_ms` and `release_ms` poles.
     - When sidechain level `> threshold_db`, compute soft gain reduction `gr_db = (-(level_db - threshold_db)).clamp(-max_reduction_db, 0.0)`, linear `g = db_to_linear(gr_db)`.
     - Apply phase-coherent split-band attenuation: `y = x - sidechain_bp * (1.0 - g)`, wet-blended via smooth `Gain` ramp on enable/disable.
     - Return `(y, wet * gr_db)`.
   - **Unambiguous Gain Reduction telemetry:** `Rack` reports `deesser_gr_db + comp_gr_db`, and `AudioGraph` adds `lim_gr_db` (`deesser_gr_db + comp_gr_db + lim_gr_db`, clamped `<= 0.0`), matching existing `graph.rs:572,665` additive convention.
   - Add public pure helper `pub fn eq_response_db(dsp: &AudioDspConfig, sample_rate: u32, freq_hz: f32) -> f32` evaluating exact combined magnitude response of HPF (12 or 24 dB/oct) + active 5 EQ bands (`H(e^{j\omega})`) in dB for `20.0..=20_000.0 Hz`, reused directly by Desktop UI.

2. **Zero-Alloc Per-Sample Sidechain Auto-Ducking in `AudioGraph` (`crates/openmix-audio/src/graph.rs` & `control.rs`):**
   - **Compact incremental RT commands (zero enum bloat):**
     - Add `RtAudioCommand::DuckingEnabled(bool)` and `RtAudioCommand::DuckRuleSet(usize, Option<RtDuckRule>)` (`index in 0..MAX_DUCK_RULES`).
     - `AudioController::sync_ducking(&mut self, commands: &mut Vec<Command>)` emits `DuckingEnabled` + up to 16 `DuckRuleSet` commands in a single atomic `commit()` chunk!
     - Re-run `sync_ducking` on `AudioControlDelta::DuckingUpdated`, `FullSync`, `InputAdded`, `InputRemoved`, AND `attach_input_stream` (since a stream can bind a `SlotIndex` before `InputAdded` arrives).
   - **Per-sample 1-sample causal evaluation inside `AudioGraph::tick()` (zero allocations, zero feedback loops):**
     - Store `prev_input_key: [f32; MAX_INPUT_SLOTS]` and `prev_bus_key: [f32; 8]` (updated at the end of each sample with the post-DSP peak level of each active input / pre-duck bus — 1-sample 20.8 µs causal delay @ 48 kHz guarantees zero algebraic feedback cycles even for cross-coupled bus/input pairs!).
     - For each of the 16 fixed `DuckSlot`s (each holding `Option<RtDuckRule>` + `DuckEnvelope { gain_db: f32, hold_remaining: usize, active_duck_db: f32 }`):
       - When `ducking_enabled` and rule is active: read key amplitude from `prev_input_key[src]` or `prev_bus_key[src]`, compare `20.0 * key.max(1e-6).log10() >= threshold_db`; drive smooth attack → hold → release envelope between `0.0 dB` and `duck_amount_db`.
       - When `!ducking_enabled` or rule cleared: smoothly release `gain_db` back to `0.0 dB` (click-free!).
     - Aggregate minimum (strongest negative) `duck_db` per input slot (`input_duck_db[slot]`) and per bus (`bus_duck_db[bus]`), apply `db_to_linear(duck_db)` to the target input (post-DSP, pre-fader/routing) or target bus (post-sum, pre-limiter — explicitly documenting that bus ducking applies to the main bus mix and monitor/recording/stream taps while keeping pre-fader per-input mix-minus taps clean).
   - **Metering (`types.rs`, `meter.rs`, `control.rs`, `openmix-app/src/audio.rs`):**
     - Add `pub duck_reduction_db: f32` to `ChannelMeter` (`types.rs`) and `duck_reduction_db: AtomicFloat` to `AtomicLevels` (`meter.rs`).
     - Populate `StereoMeterReading.gain_reduction_db` and `StereoMeterReading.duck_reduction_db` inside `AudioController::frame_from_snapshot()` (used by `export_core_meter_frame()` and `export_core_meter_frame_and_auto_switch()`).

---

### 2.3 API v1, Web Controller, Desktop UI, Companion & i18n (Track A)

1. **`CommandSink::reset_loudness` & HTTP/JSON v1 (`openmix-api`, `openmix-app`):**
   - Add `fn reset_loudness(&self) -> Result<(), ApiError>` to `CommandSink` (`crates/openmix-api/src/engine.rs`), defaulting to `Err(ApiError::Unsupported("loudness reset unavailable".into()))` and implemented in `crates/openmix-app/src/control.rs` (`Gateway`) by dispatching `AudioCommand::ResetLoudness` to `AudioBridge`.
   - New dedicated route module `crates/openmix-api/src/http/audio_dsp.rs`:
     - `GET /api/v1/audio/dsp/input/{input}` → `{ "input_id", "dsp": AudioDspConfig }`.
     - `POST /api/v1/audio/dsp/input/{input}` → applies `AudioDspConfig` via `SetInputAudioDsp`, returns `ok`, `revision`, `events`.
     - `GET /api/v1/audio/dsp/bus/{bus}` → accepts `"master"`/`"M"`/`"A"`..`"G"`, returns `{ "bus", "dsp": AudioDspConfig }`.
     - `POST /api/v1/audio/dsp/bus/{bus}` → applies `AudioDspConfig` via `SetBusDsp`, returns `ok`, `revision`, `events`.
     - `POST /api/v1/audio/dsp/preset` → `{ "target": {"Input": "<uuid>"} | {"Bus": "Master"|"BusA"..}, "preset": "BroadcastVoice"|"PodcastVocal"|"MusicBed"|"MasterEbuR128"|"MasterStreaming14"|"Flat" }`, dispatches `ApplyInputAudioDspPreset` / `ApplyBusAudioDspPreset`.
     - `GET /api/v1/audio/ducking` → returns `AutoDuckConfig`.
     - `POST /api/v1/audio/ducking` → replaces `AutoDuckConfig` via `SetAudioDuckingConfig`.
     - `POST /api/v1/audio/ducking/enabled` → `{ "enabled": bool }` via `SetAudioDuckingEnabled`.
     - `GET /api/v1/audio/loudness-target` → `{ "target": LoudnessTargetConfig, "current": LoudnessReading }`.
     - `POST /api/v1/audio/loudness-target` → replaces `LoudnessTargetConfig` via `SetLoudnessTarget`.
     - `POST /api/v1/audio/loudness/reset` → calls `CommandSink::reset_loudness()`.
   - Named functions (additive to `functions/catalog.rs` and `functions/mod.rs`):
     - `ApplyAudioDspPreset` (`Input` or `Bus` + `Value`: preset name)
     - `SetDuckingEnabled` (`Value`: bool)
     - `ToggleDucking`
     - `ResetLoudness` (dispatched via `CommandSink::reset_loudness()`)
   - Advertise `"broadcast_audio_dsp"` and `"audio_auto_ducking"` in `GET /api/v1/version` `capabilities` and update `crates/openmix-api/tests/contract_v1.rs` and `docs/contracts/api-v1.md`.

2. **Desktop UI (`openmix-ui`):**
   - Extract & upgrade DSP controls from `crates/openmix-ui/src/dialogs/settings.rs:948-1021` into dedicated `crates/openmix-ui/src/dialogs/audio_dsp.rs`:
     - **Preset Bar:** 1-click buttons (*Flat*, *Broadcast Voice*, *Podcast Vocal*, *Music Bed*, *Master EBU R128*, *Master Streaming -14*).
     - **Interactive 5-Band Parametric EQ Curve Canvas:** Logarithmic `20 Hz – 20 kHz` × `-18 dB – +18 dB` graph painted via `egui::Painter` calling `openmix_audio::eq_response_db`, with draggable band handles + compact band table (`Enable`, `Kind`, `Freq Hz`, `Q`, `Gain dB`) + HPF `12/24 dB/oct` slope selector.
     - **Broadcast Dynamics Panels:** **De-Esser** (`Enable`, `Freq`, `Q`, `Threshold`, `Max Reduction`, `Attack/Release`), **Noise Gate** (`Enable`, `Threshold`, `Hysteresis`, `Range`, `Attack/Hold/Release`), **Compressor** (`Enable`, `Threshold`, `Ratio`, `Knee`, `Attack/Release`, `Makeup`, `Auto-Makeup`), and **True-Peak Limiter** (`Enable`, `Ceiling dBTP`, `Lookahead`, `Release`, `True-Peak 4×`) + live **GR (`gain_reduction_db`) & Duck (`duck_reduction_db`) bars** inside the modal.
   - **Auto-Ducking & Broadcast Loudness Modal** (opened from a dedicated `DUCK / LUFS` button in the Mixer header in `mixer.rs`):
     - Global Auto-Ducking toggle + Rule Editor (`Name`, `Enabled`, `Source Input/Bus`, `Target Input/Bus`, `Threshold dB`, `Duck Amount dB`, `Attack/Hold/Release ms`) with live attenuation readout (`-X.X dB`).
     - Broadcast Loudness Target selector (*EBU R128 -23*, *ATSC A/85 -24*, *Streaming -14*, *Podcast -16*, *Custom*) with live Momentary / Short-Term / Integrated LUFS & True-Peak dBTP readouts color-coded against `target_lufs ± tolerance_lu` and `true_peak_ceiling_dbtp`, plus `Reset`.
   - **Mixer Strip Enhancements (`mixer.rs`):** Compact amber GR/Duck mini-indicator when `gain_reduction_db < -0.5` or `duck_reduction_db < -0.5`, and target-aware color coding on the header LUFS readout.

3. **Web Controller, Companion & i18n (Track A):**
   - Web Controller (`controller.html`): Compact Broadcast Audio strip with live Master LUFS vs. target, True-Peak badge, Auto-Ducking Toggle, and Reset Loudness button (zero horizontal overflow across 12 layouts; dynamic CSP in `controller.rs` passes cleanly).
   - Companion (`companion/`): Actions `audio_ducking_toggle`, `audio_ducking_set_enabled`, `audio_dsp_apply_preset`, `audio_reset_loudness`, feedback `audio_ducking_enabled`, variables `audio_ducking_enabled` & `audio_loudness_target_lufs`, and presets.
   - i18n (`openmix-i18n`): All Track A strings in `en`, `pt-BR`, and `es`, passing `i18n_completeness` and Latin glyph coverage tests.

---

## 3. Track B — Multi-Step Macros, Persisted Triggers & Native MIDI/OSC (#44)

### 3.1 Core Data Model, Validation, Persistence & Undo/Redo (`openmix-core`)

Keep all new Track B core types cleanly isolated in `crates/openmix-core/src/automation.rs` and command handlers in `crates/openmix-core/src/engine/automation.rs` (extending `ROUTES` in `engine/mod.rs` from 14 to 15).

1. **Multi-Step Macro Definitions (`crates/openmix-core/src/automation.rs`):**
   - Constants:
     - `pub const MAX_MACROS: usize = 128;`
     - `pub const MAX_MACRO_STEPS: usize = 64;`
     - `pub const MAX_MACRO_WAIT_MS: u32 = 60_000;`
     - `pub const MAX_MACRO_CALL_DEPTH: usize = 4;`
     - `pub const MAX_CONCURRENT_MACRO_RUNS: usize = 16;`
     - `pub const MAX_SHORTCUT_RULES: usize = 256;`
     - `pub const MAX_ACTIVATOR_RULES: usize = 256;`
   - **`MacroStepKind`** (`#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]`):
     - `Function { function: String, #[serde(default, skip_serializing_if = "Option::is_none")] target: Option<InputTarget>, #[serde(default)] value: String, #[serde(default)] duration_ms: u32, #[serde(default, skip_serializing_if = "Option::is_none")] selected_name: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] selected_index: Option<i32>, #[serde(default)] mix: MixId, #[serde(default, skip_serializing_if = "Option::is_none")] channel: Option<u8> }` (`duration_ms <= 30_000`, matching `ShortcutEngine` bounds)
     - `Wait { duration_ms: u32 }` (validated `0..=MAX_MACRO_WAIT_MS`)
   - **`MacroStep`** (`#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]`):
     - `pub enabled: bool` (default `true`)
     - `pub label: String` (`<= 64` chars)
     - `pub continue_on_error: bool` (default `false`)
     - `pub kind: MacroStepKind`
   - **`MacroDefinition`** (`#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]`):
     - `pub id: Uuid`
     - `pub name: String` (non-empty trimmed, `<= 64` chars)
     - `pub description: String` (`<= 256` chars)
     - `pub category: InputCategory` (default `InputCategory::None`)
     - `pub allow_concurrent: bool` (default `false`)
     - `pub steps: Vec<MacroStep>` (validated `len <= MAX_MACRO_STEPS`)

2. **Persisted Shortcuts, Triggers, Activators & MIDI/OSC Settings (`AutomationConfig`):**
   - Pure serializable model types in `openmix-core::automation` (with lossless `From`/`TryFrom` conversions to `openmix-api::shortcuts::*` so existing `openmix-api` public wire types stay 100% compatible):
     - `PersistedKeyModifiers`, `PersistedMidiMessageKind`, `PersistedInputTriggerKind`, `PersistedTriggerSource`, `PersistedShortcutAction` (`duration_ms <= 30_000`, `delay_ms <= 60_000`, `Option` fields marked `skip_serializing_if = "Option::is_none"`), `PersistedShortcutRule`
     - `PersistedActivatorKind`, `PersistedActivatorTarget` (`MidiOut { #[serde(default, skip_serializing_if = "Option::is_none")] device: Option<String>, channel: u8, kind, number: u8, on_value: u8, off_value: u8 }`, `OscOut { target_addr: String, address: String }`), `PersistedActivatorRule`
     - **`MidiOscSettings`** (`#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]`, `#[serde(default)]`):
       - `pub osc_enabled: bool` (default `false`)
       - `pub osc_listen_host: String` (default `"127.0.0.1"`, validated IP literal; canonicalized IP must be loopback and non-unspecified unless `allow_remote_osc == true`)
       - `pub osc_listen_port: u16` (default `9000`, validated `0` or `1024..=65535`)
       - `pub allow_remote_osc: bool` (default `false`)
       - `pub midi_enabled: bool` (default `false`)
       - `#[serde(default, skip_serializing_if = "Option::is_none")] pub midi_input_device: Option<String>`
       - `#[serde(default, skip_serializing_if = "Option::is_none")] pub midi_output_device: Option<String>`
   - **`AutomationConfig`** (`#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]`, `#[serde(default)]`):
     - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub macros: Vec<MacroDefinition>`
     - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub shortcuts: Vec<PersistedShortcutRule>`
     - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub activators: Vec<PersistedActivatorRule>`
     - `#[serde(default, skip_serializing_if = "MidiOscSettings::is_default")] pub midi_osc: MidiOscSettings`
     - `AutomationConfig::is_default(&self) -> bool` returns `true` iff all collections are empty and `midi_osc.is_default()`.
   - Add `#[serde(default, skip_serializing_if = "crate::AutomationConfig::is_default")] pub automation: crate::AutomationConfig` to **both** `StudioSnapshot` (`crates/openmix-core/src/snapshot.rs`) and `StudioPreset` (`crates/openmix-core/src/preset.rs`, placed after `auto_switch` for deterministic Track A/B merge ordering).
   - **Validation & Dangling-Input Policy:**
     - Unique IDs across `macros`, `shortcuts`, `activators`; collection size caps enforced.
     - Reject invalid MIDI channels (`1..=16`), MIDI numbers/values (`0..=127`), invalid OSC addresses (must start with `'/'`, ASCII printable, no whitespace, `<= 128` chars), invalid `SocketAddr` literals in `OscOut.target_addr`, and non-loopback/unspecified IP literals when `!allow_remote_osc`.
     - **Dangling `InputId` handling:** Consistent with `RemoveInput` pruning, `preset::check_input_refs` rejects `InputEvent { input }` triggers and `ActivatorRule { input: Some(id) }` whose `id` is not present in `preset.inputs`, while `MacroStepKind::Function` / `ShortcutAction.target` may reference dynamic/optional targets evaluated safely at runtime. Removing an input (`crates/openmix-core/src/engine/rack.rs`) automatically prunes `InputEvent` triggers and `ActivatorRule`s referencing the removed `InputId` and emits `AutomationUpdated`.

3. **Core Commands, Events, Recovery & Undo/Redo:**
   - `CoreCommand` additive variants (all added to `config_history_action()` in `crates/openmix-core/src/engine/history.rs`):
     - `UpsertMacro { macro_def: MacroDefinition }`
     - `RemoveMacro { id: Uuid }`
     - `UpsertAutomationShortcut { rule: PersistedShortcutRule }`
     - `RemoveAutomationShortcut { id: Uuid }`
     - `UpsertAutomationActivator { rule: PersistedActivatorRule }`
     - `RemoveAutomationActivator { id: Uuid }`
     - `SetMidiOscSettings { settings: MidiOscSettings }`
     - `ReplaceAutomationConfig { config: AutomationConfig }`
   - `StudioEventKind` additive variant: `AutomationUpdated`.
   - Update `crates/openmix-core/src/engine/history.rs`: patch `self.state.automation` in `restore()` and emit `StudioEventKind::AutomationUpdated` in `apply_config_history()` whenever `automation` changed.
   - Update `crates/openmix-recovery/src/sanitize.rs` per §1.
   - Update `docs/contracts/preset-v1.schema.json` additively and extend `crates/openmix-core/tests/preset_contract_v1.rs` to test non-default `automation` JSON + TOML round-trips while keeping all 5 legacy goldens byte-identical.

---

### 3.2 Single-Source-of-Truth Sync, Macro Runner, Native OSC 1.0 UDP & Native MIDI (`openmix-api`, `openmix-app`)

1. **Single-Source-of-Truth Synchronization (`ShortcutEngine` ↔ `StudioEngine`):**
   - `StudioSnapshot.automation` is the authoritative state for macros, shortcuts, activators, and MIDI/OSC settings.
   - Add `ShortcutEngine::sync_from_automation(&self, automation: &AutomationConfig, revision: u64)` guarded by a monotonic `last_synced_revision: u64` inside `Rules` (with explicit force-sync on `PresetLoaded` / `StudioReset` where revision may reset or jump) so out-of-order async events can NEVER revert a newer state!
   - `ShortcutEngine::start()` subscribes to `StudioEventKind::AutomationUpdated | PresetLoaded | StudioReset | ConfigHistoryApplied` and calls `sync_from_automation` automatically (works in **both** production `ControlActor` and `openmix-api` `TestEngineActor`!).
   - In HTTP handlers (`POST /api/v1/shortcuts`, `DELETE /api/v1/shortcuts/{id}`, `POST/DELETE /api/v1/macros*`, `POST/DELETE /api/v1/activators*`, `POST /api/v1/automation/midi-osc`), after `CoreCommand` succeeds, immediately call `state.shortcuts.sync_from_automation(&snapshot.automation, snapshot.revision)` BEFORE returning HTTP 200/204 so immediate subsequent `GET /api/v1/shortcuts` or `handle_key()` calls NEVER observe stale state!
   - `GET /api/v1/shortcuts` reads from `StudioSnapshot.automation.shortcuts` (mapped to `ShortcutRule`) — zero dual-source drift.

2. **Deadlock-Free Multi-Step Macro Runner (`crates/openmix-api/src/shortcuts/macros.rs`):**
   - **Critical Mutex Discipline (NO `ApiDispatcher::mutation` deadlock):**
     - Intercept `RunMacro`, `StopMacro`, and `StopAllMacros` directly in **both** `ShortcutEngine::execute_function()` (before calling `self.dispatcher.execute`, matching `ClearPendingTriggers`) AND `ShortcutEngine::execute_action()`!
     - `RunMacro` validates macro existence, enforces `MAX_MACRO_CALL_DEPTH = 4` (via `tokio::task_local! { static MACRO_CALL_STACK: Vec<Uuid>; }`) and `MAX_CONCURRENT_MACRO_RUNS = 16`, and **spawns a detached Tokio task** on `self.tasks` — NEVER awaiting macro completion while holding `ApiDispatcher::mutation`!
     - **Self-recursion & `allow_concurrent == false` guard:** If `MACRO_CALL_STACK` already contains `macro_def.id` (direct or indirect cycle `A -> A` or `A -> B -> A`), reject immediately with `ApiError::InvalidParameter` (or stop step cleanly) WITHOUT cancelling the caller's own token! Otherwise, if `!macro_def.allow_concurrent`, cancel any prior non-ancestor in-flight run of `macro_def.id` before starting the new run.
     - Each enabled step executes sequentially:
       - `MacroStepKind::Wait { duration_ms }`: cancellable `tokio::select!` sleep cancelled on `StopMacro`, `StopAllMacros`, `ClearPendingTriggers`, `session_revision` change, or shutdown.
       - `MacroStepKind::Function { .. }`: executes via `ShortcutEngine::execute_action` (with `MACRO_CALL_STACK` extended for nested `RunMacro` calls). Halts the macro on error unless `step.continue_on_error == true`.
   - Maintain lock-free / lightweight `MacroRuntimeStatus` (`running_macro_ids: Vec<Uuid>`, `last_completed: Option<MacroRunOutcome>`, `total_runs: u64`) without incrementing `StudioSnapshot::revision`.
   - Named functions (additive to `functions/catalog.rs`): `RunMacro`, `StopMacro`, `StopAllMacros`.

3. **Backend Trait Extensions & Persistent Inbound Channel Invariant (`crates/openmix-api/src/shortcuts/model.rs`):**
   - Extend `MidiBackend` and `OscBackend` with default no-op methods (keeping `MockMidiBackend` and `MockOscBackend` 100% compatible):
     - `MidiBackend`: `fn reconfigure(&self, _settings: &MidiOscSettings) -> Result<(), String> { Ok(()) }`, `fn list_devices(&self) -> MidiDeviceInventory { MidiDeviceInventory::default() }`, `fn rescan(&self) -> MidiDeviceInventory { self.list_devices() }`, `fn last_inbound(&self) -> Option<MidiInboundEvent> { None }`.
     - `OscBackend`: `fn reconfigure(&self, _settings: &MidiOscSettings) -> Result<(), String> { Ok(()) }`, `fn bound_addr(&self) -> Option<SocketAddr> { None }`, `fn last_inbound(&self) -> Option<OscInboundEvent> { None }`.
   - **Persistent Inbound Sender Invariant:** `ShortcutEngine::start()` calls `take_inbound_rx()` once at startup. Both `UdpOscBackend` and `NativeMidiBackend` MUST create their `mpsc::channel(256)` at construction and keep pushing into the **same `mpsc::Sender`** across every live `reconfigure()` / `rescan()` so inbound routing never goes silent after changing ports or devices!

4. **Pure-Rust Native OSC 1.0 UDP Backend (`crates/openmix-api/src/shortcuts/osc_udp.rs`, `#![forbid(unsafe_code)]`):**
   - Clean-room OSC 1.0 packet encoder/decoder supporting address patterns, `,f`/`,i`/`,s`/`,T`/`,F`/empty type tags, and OSC `#bundle` (recursion depth `<= 4`), enforcing `<= 4096` bytes, 4-byte alignment, valid UTF-8, and finite floats.
   - `UdpOscBackend`: binds async `tokio::net::UdpSocket` on `reconfigure()`, cancels the previous listener task cleanly before rebinding, enforces canonical loopback policy (`allow_remote_osc`) on both bind host and `send_osc` destination, blocks self-loop UDP sends to the active listen address, pushes inbound events to the persistent `mpsc::Sender` AND records `last_inbound` for OSC Learn.

5. **Native Cross-Platform MIDI Backend (`crates/openmix-api/src/shortcuts/midi_native.rs`, feature `midi-backend`):**
   - Uses `midir` (MIT) with `#![forbid(unsafe_code)]` in OpenMix code; wraps active `midir` input/output connections inside `Mutex<Option<...>>` so `NativeMidiBackend` satisfies `Send + Sync + Debug`.
   - Parses standard 3-byte MIDI channel voice messages (`NoteOff`, `NoteOn` with velocity 0 → `NoteOff`, `ControlChange`, 14-bit `PitchBend` scaled to `0..=127`), pushes to the persistent `mpsc::Sender`, records `last_inbound` for MIDI Learn, and sends 3-byte MIDI messages for `MidiOut` activators.
   - Gracefully returns `MidiDeviceInventory { available: false, error: Some(...) }` without panicking when OS MIDI is unavailable (e.g., headless CI Linux without `/dev/snd/seq`).
   - Wire both `UdpOscBackend` and `NativeMidiBackend` in `crates/openmix-app/src/lib.rs` (enabling `openmix-api/midi-backend` in `crates/openmix-app/Cargo.toml`) and synchronize on every `AutomationUpdated` / `PresetLoaded` / `StudioReset` / `ConfigHistoryApplied`.

---

### 3.3 API v1, Web Controller, Desktop UI, Companion & i18n (Track B)

1. **HTTP/JSON v1 Endpoints (`crates/openmix-api/src/http/automation.rs`):**
   - `GET /api/v1/macros` → `{ "macros": Vec<MacroDefinition>, "runtime": MacroRuntimeStatus }`.
   - `POST /api/v1/macros` → upserts `MacroDefinition` via `CoreCommand::UpsertMacro` (generates UUID if omitted), syncs `ShortcutEngine`, returns `{ "ok": true, "id", "revision", "events" }`.
   - `DELETE /api/v1/macros/{id}` → removes via `CoreCommand::RemoveMacro`.
   - `POST /api/v1/macros/{id}/run`, `POST /api/v1/macros/{id}/stop`, `POST /api/v1/macros/stop-all`.
   - `GET /api/v1/activators`, `POST /api/v1/activators`, `DELETE /api/v1/activators/{id}` → persisted via `StudioEngine` + synced to `ShortcutEngine`.
   - `GET /api/v1/automation/midi-osc` → `{ "settings": MidiOscSettings, "midi_devices": MidiDeviceInventory, "osc_bound_addr": Option<String>, "last_midi": Option<MidiInboundSummary>, "last_osc": Option<OscInboundSummary> }`.
   - `POST /api/v1/automation/midi-osc` → updates `MidiOscSettings` via `CoreCommand::SetMidiOscSettings` + reconfigures backends.
   - `POST /api/v1/automation/midi/rescan` → rescans OS MIDI devices and returns `MidiDeviceInventory`.
   - Existing `GET/POST /api/v1/shortcuts` and `DELETE /api/v1/shortcuts/{id}` stay 100% backward-compatible and persist through `StudioEngine` (`automation.shortcuts`) + immediate `sync_from_automation`.
   - Advertise `"macros"`, `"native_osc"`, `"native_midi"` in `GET /api/v1/version` `capabilities` and update `crates/openmix-api/tests/contract_v1.rs` and `docs/contracts/api-v1.md`.

2. **Desktop Automation Studio UI (`openmix-ui`, `crates/openmix-ui/src/dialogs/shortcuts.rs` + `dialogs/macros.rs`):**
   - **Fix `AppUiBackend` shortcut ID bug (`crates/openmix-app/src/ui.rs` + `crates/openmix-ui/src/backend.rs`):** Replace the local `u64` `shortcut_ids` filter shim with real `Uuid` directly from `StudioSnapshot.automation` so presets and HTTP-created rules are ALWAYS visible and editable in Desktop UI!
   - Upgrade the *Shortcuts & Triggers* modal into a 4-tab **Automation & Control** dialog (also reachable via a quick **`MACROS`** pill in the top bar):
     1. **Macros Tab:** List of saved macros with category color badge, step count, live `RUNNING` badge, 1-click **Run** / **Stop** / **Edit** / **Delete**, plus **Step Builder** (add/remove/reorder `Function` or `Wait`, searchable function dropdown from `function_catalog()`, input picker, value, duration, `continue_on_error`, `allow_concurrent`).
     2. **Shortcuts & Triggers Tab:** Filterable table + rule editor supporting **Keyboard** (Key Capture), **MIDI** (1-click **MIDI Learn** polling `last_midi`), **OSC** (1-click **OSC Learn** polling `last_osc`), and **Input Events** (`OnTransitionIn`, `OnTransitionOut`, `OnOverlayIn`, `OnOverlayOut`, `OnCompletion`, `OnAudioThresholdDb`, `OnSourceConnected`, `OnSourceDisconnected`), plus searchable **Function Picker** (including `RunMacro` with macro selector).
     3. **Activators Tab:** Outbound bidirectional **MIDI Out** and **OSC Out** activator editor.
     4. **MIDI / OSC Settings Tab:** Enable toggles, OSC Listen Host/Port + `Allow Remote OSC` warning toggle, MIDI Input/Output dropdowns + **Rescan MIDI**, and live **Inbound MIDI/OSC Activity Monitor**.

3. **Web Controller, Companion & i18n (Track B):**
   - Web Controller (`controller.html`): Compact **Macros** deck displaying saved macros as 1-click color-coded buttons with live running indicator and `Stop All` (zero horizontal overflow across 12 layouts; dynamic CSP in `controller.rs` passes cleanly).
   - Companion (`companion/`): Bump module to `1.6.0` with actions `macro_run`, `macro_stop`, `macro_stop_all`, feedback `macro_running`, variable `macros_running_count`, and dynamic presets.
   - i18n (`openmix-i18n`): All Track B strings in `en`, `pt-BR`, and `es`, passing `i18n_completeness` and Latin glyph coverage tests.

---

## 4. Parallel Integration & Merge Hygiene (Track A + Track B)

To enable clean parallel implementation in isolated worktrees (`feat/v160-audio-dsp` and `feat/v160-macros-midi-osc`):
- **Dedicated new modules (zero conflict):**
  - Track A owns `openmix-core/src/audio_dsp.rs`, `openmix-api/src/http/audio_dsp.rs`, `openmix-ui/src/dialogs/audio_dsp.rs`.
  - Track B owns `openmix-core/src/automation.rs`, `openmix-core/src/engine/automation.rs`, `openmix-api/src/shortcuts/{macros,osc_udp,midi_native}.rs`, `openmix-api/src/http/automation.rs`, `openmix-ui/src/dialogs/macros.rs`.
- **Known shared merge hotspots (reconciled carefully during integration):**
  - `openmix-core/src/{lib,command,event,snapshot,preset}.rs`, `openmix-core/src/engine/{mod,history,rack}.rs` (`ROUTES` `[Route; 14]` → `15`)
  - `openmix-recovery/src/sanitize.rs`
  - `openmix-api/src/http/{mod,controller}.rs`, `openmix-api/src/http/controller.html`, `openmix-api/src/functions/{mod,catalog}.rs`, `openmix-api/tests/contract_v1.rs`
  - `openmix-i18n/` catalogs (`en`, `pt-BR`, `es`), `openmix-ui/src/{dialogs,backend,app}.rs`
  - `docs/contracts/{preset-v1.schema.json,api-v1.md}`, `companion/` (`1.6.0`)
- **Deterministic ordering conventions:**
  - `StudioPreset`: Track A adds fields inside `AudioDspConfig` (`pro`) and `AudioControlState` (`ducking`, `loudness_target`); Track B appends `automation` after `auto_switch`.
  - `/api/v1/version` `capabilities` after `"voice_auto_switch"`: `"broadcast_audio_dsp"`, `"audio_auto_ducking"`, `"macros"`, `"native_osc"`, `"native_midi"`.

---

## 5. Verification & Acceptance Criteria

Release `v1.6.0` is complete only when ALL of the following pass on the release candidate:

1. **Frozen `v1` Contract & Recovery Gates:**
   - `preset_contract_v1`: All 5 golden legacy fixtures (`v0_1_minimal`–`v0_6_ecosystem`) load with zero migration steps and round-trip byte-identically in JSON and TOML (omitting default `pro`, `ducking`, `loudness_target`, and `automation`); `preset-v1.schema.json` validates `v1.6.0` presets containing non-default Track A and Track B configs.
   - `contract_v1`: All frozen v1 function names preserved; new Track A & Track B routes, named functions, and exact 5 new capabilities verified with `X-OpenMix-Api-Version: 1`.
   - `openmix-recovery`: Crash recovery tests verify `ducking.enabled == false`, `osc_enabled == false`, `midi_enabled == false`, `allow_remote_osc == false`, `osc_listen_host == "127.0.0.1"`, non-loopback `OscOut` activators stripped, all sensitive strings scrubbed, and sanitized presets re-validate cleanly.
2. **Track A — Broadcast Audio DSP Pro Gates:**
   - **Shared Range Contract & Legacy Sync:** Contract test verifies `openmix-core` DSP validation bounds match `openmix-audio::validate_dsp` identically; toggling a `pro` field (e.g. `hpf_slope` or `deesser.enabled`) on a legacy 3-band EQ preset preserves existing `eq_{low,mid,high}_gain_db`.
   - **RT Zero-Alloc & Math Verification (`openmix-audio`):**
     - `crates/openmix-audio/tests/rt_zero_alloc.rs` passes with **0 heap allocations** while running 5-band parametric EQ + De-Esser + Gate + Comp + True-Peak Limiter + active Sidechain Auto-Ducking rules.
     - De-Esser (constant-0 dB-peak RBJ BPF) attenuates `6.5 kHz` sibilance while leaving `400 Hz` fundamental within `< 0.5 dB`; `eq_response_db()` matches steady-state biquad measurement within `±0.2 dB`.
     - Sidechain Auto-Ducking attenuates target input/bus by `duck_amount_db` (±0.5 dB) within `attack_ms`, holds for `hold_ms`, releases smoothly over `release_ms`, restores unity click-free when disabled/removed, and publishes live `duck_reduction_db` and `gain_reduction_db` into `AudioMeterFrame`.
   - **Undo/Redo & Input Removal:** Removing a ducking-referenced input prunes the rule cleanly; Undo/Redo restores DSP, ducking, and loudness target configs accurately.
3. **Track B — Macros, Persisted Triggers & Native MIDI/OSC Gates:**
   - **Macro Engine Gates:** Ordered execution (`Function` → `Wait` → `Function`), non-blocking spawn (no `ApiDispatcher::mutation` deadlock), cancellation (`StopMacro` / `StopAllMacros` / `LoadPreset` session change), `continue_on_error` true vs false, `allow_concurrent == false` superseding prior non-ancestor run, and deterministic rejection of direct/indirect recursion (`A -> A`, `A -> B -> A`) and depth `> 4`.
   - **Pure-Rust OSC 1.0 UDP Gates:** Codec round-trips (messages, bundles, `,f`/`,i`/`,s`/`,T`/`,F`, rejection of `>4096B`, non-UTF-8, bad alignment, `NaN`/`±Inf`, depth `>4`), live loopback UDP `127.0.0.1:0` test triggering a Macro + continuous fader AND receiving outbound OSC Activator tally packets back over UDP, canonical loopback policy rejecting `0.0.0.0`, `::`, `::ffff:192.0.2.1` when `!allow_remote_osc`, self-loop prevention, and persistent-sender continuity across live `reconfigure()`.
   - **Native MIDI (`midir`) & Persistence Gates:** `--features midi-backend` compiles cleanly on all 3 OSes; graceful enumeration without hardware; mock/loopback MIDI Note/CC/PitchBend inbound trigger + outbound Activator LED test; saving & reloading a `StudioPreset` restores all Macros, Shortcuts, Activators, and MIDI/OSC settings identically and surfaces them immediately in Desktop UI (`Uuid`-backed, no `shortcut_ids` drop bug).
4. **i18n, UI Layout & Companion Gates:**
   - `openmix-i18n` `i18n_completeness` + Latin glyph coverage tests 100% green (`en`, `pt-BR`, `es`).
   - `openmix-ui` `locale_tests` (DPI 100%–200%, 125% zoom, pseudo-locale, hit-testing) and Web Controller 12-layout responsive check green with Broadcast DSP, Ducking/Loudness, and Automation/Macro UIs.
   - `companion/` `1.6.0`: `npm test`, `npm run check`, `npm pack --dry-run` 100% green.
5. **Workspace, 3-OS CI & Live RTX 3080 Headless QA Gates:**
   - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`wasapi-backend`, `cpal-backend`, `midi-backend`, `desktop`), `cargo test --workspace -j 2`, and 3-OS GitHub Actions CI (`windows-latest`, `ubuntu-latest`, `macos-15`) 100% green.
   - Live RTX 3080 headless QA run verifying: (a) applying `BroadcastVoice` preset + custom 5-band EQ/De-Esser via `/api/v1/audio/dsp/*` and verifying live loudness target & `ResetLoudness`, (b) live Sidechain Auto-Ducking rule attenuating a music bed when a voice input speaks (`duck_reduction_db < -6 dB` observed live on `/api/v1/state?meters=true`), (c) creating & running a multi-step Macro (`SetPreview` → `Wait 250ms` → `Cut` → `OverlayInput1In`) via `/api/v1/macros`, (d) live loopback UDP OSC packet triggering a Macro and receiving an outbound OSC Activator tally packet on a local UDP listener, and (e) preset save/reload round-trip preserving all DSP, Ducking, Macros, Shortcuts, Activators, and MIDI/OSC settings.
