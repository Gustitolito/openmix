# Spec 12 — Instant Replay & Multi-Camera Rolling Buffer (`v0.5.0`)

- **Document ID:** `SPEC-12`
- **Crates:** `openmix-core`, `openmix-video`, `openmix-compositor`, `openmix-api`, `openmix-ui`, `openmix-app`
- **Status:** Active (`v0.5.0` Milestone — Issue `#8`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]`, `clippy::pedantic` clean, `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

`v0.5.0` adds a broadcast-grade **Instant Replay & Multi-Camera Rolling Buffer** subsystem to OpenMix:

1. **100% Original Apache-2.0 Architecture:** No proprietary replay containers, codec SDKs, licensing tiers, or angle limits. All 4 synchronized camera channels, dual playback channels (`A`/`B`), slow-motion interpolation, highlight banks, stinger transitions, Web Controller replay controls, and MP4/MKV clip export are unconditionally enabled for every user.
2. **Synchronized Multi-Camera Capture (`1..=4` inputs):** Up to 4 live studio inputs are continuously captured on the production `MasterClock` timeline into a bounded **RAM** or **Disk** rolling buffer. Every stored frame is intra-frame decodable and indexed by monotonic capture time (`capture_ms`), guaranteeing instant random seek, frame-accurate `-1`/`+1` stepping, and glitch-free mid-playback camera angle switching (`Cam 1` ↔ `Cam 4`).
3. **Bounded Memory & Disk Safety:** Replay storage NEVER holds `FrameBufferPool` slabs across frames (preventing pool exhaustion). RAM mode strictly enforces `max_memory_mb`; Disk mode writes rotating open-format `.omxr` segments inside a validated directory, prunes expired segments automatically, stops gracefully if free disk space drops below `min_free_disk_mb`, and **pins** frames/segments referenced by saved Replay Events so rolling eviction never corrupts marked highlights.
4. **Backward-Compatible Presets (`PRESET_SCHEMA_VERSION = 1`):** All new fields on `StudioSnapshot`, `StudioPreset`, and `InputSourceConfig` use `#[serde(default)]` and clean referential integrity checks so every `v0.1`–`v0.4` JSON/TOML preset loads without migration failure.
5. **Non-Blocking Real-Time Safety:** Audio RT callbacks remain zero-allocation. Buffer encoding, disk I/O, JPEG decoding, slow-motion blending, and FFmpeg clip export run exclusively on dedicated background workers — never blocking `StudioEngine`, `openmix-audio`, or the `wgpu` compositor render thread.

---

## 1. Domain Model (`openmix-core`)

### 1.1 Typed IDs & Input Kind (`crates/openmix-core/src/ids.rs`, `crates/openmix-core/src/input.rs`)

Add `ReplayEventId(Uuid)` in `ids.rs` (same serde/Display/FromStr/Ord pattern as `InputId` and `DataSourceId`).

Add `ReplayChannel` in `crates/openmix-core/src/replay.rs` (re-exported from `lib.rs`):
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayChannel {
    #[default]
    A,
    B,
}
```
Helpers: `ReplayChannel::ALL = [Self::A, Self::B]`, `ReplayChannel::index(self) -> usize` (`0` or `1`), `ReplayChannel::from_index(usize) -> Option<Self>`, `ReplayChannel::label(self) -> &'static str` (`"A"` / `"B"`).

Extend `InputKind` and `InputSourceConfig` (`crates/openmix-core/src/input.rs`):
- `InputKind::Replay`
  - `is_time_based()`: `true`
  - `default_has_audio()`: `true`
  - `default_auto_mix()`: `true`
- `InputSourceConfig::Replay(ReplayInputConfig)`:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
  pub struct ReplayInputConfig {
      #[serde(default)]
      pub channel: ReplayChannel,
  }
  ```
- Uniqueness / validation invariant: at most one input per `ReplayChannel` (`A` and `B`) is recommended; adding a duplicate channel input is rejected with `CoreError::Validation` (clear message: `"replay channel already assigned to an input"`), keeping `channel -> InputId` lookup deterministic.

### 1.2 Replay Configuration, Events & Runtime State (`crates/openmix-core/src/replay.rs`)

Constants:
- `pub const MAX_REPLAY_CAMERAS: usize = 4;`
- `pub const MAX_REPLAY_BANKS: usize = 8;`
- `pub const MAX_REPLAY_EVENTS: usize = 256;`
- `pub const MIN_REPLAY_SPEED: f32 = 0.10;`
- `pub const MAX_REPLAY_SPEED: f32 = 1.00;`
- `pub const MIN_BUFFER_SECONDS: u32 = 5;`
- `pub const MAX_BUFFER_SECONDS: u32 = 600;`

Configuration types:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayStorageMode {
    #[default]
    Ram,
    Disk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCaptureProfile {
    /// Captures at production resolution (up to 1920x1080).
    Native,
    /// Scales capture to 1280x720 for balanced 4-cam CPU/RAM/disk usage.
    #[default]
    P720,
    /// Scales capture to 960x540 for ultra-lightweight 4-cam RAM rolling buffers.
    P540,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplaySlowMoMode {
    /// Crisp nearest-frame hold (minimum CPU).
    Nearest,
    /// Linearly blends adjacent frames during fractional slow-motion (`speed < 1.0`).
    #[default]
    Blend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayAudioMode {
    /// Plays synchronized audio at 1.0x and automatically mutes during slow motion (< 0.99x).
    #[default]
    MuteInSlowMo,
    /// Plays time-stretched/resampled audio at all speeds.
    TimeScaled,
    /// Always muted.
    Muted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayConfig {
    /// Up to 4 studio inputs mapped to Camera 1..4 (`None` = unassigned).
    #[serde(default)]
    pub camera_inputs: [Option<InputId>; MAX_REPLAY_CAMERAS],
    /// Rolling buffer storage backend (`Ram` or `Disk`).
    #[serde(default)]
    pub storage_mode: ReplayStorageMode,
    /// Directory for `.omxr` rolling segments when `storage_mode == Disk` (and default export folder).
    #[serde(default)]
    pub storage_directory: String,
    /// Target rolling window in seconds (`5..=600`, default `60`).
    #[serde(default = "default_buffer_seconds")]
    pub buffer_seconds: u32,
    /// Maximum RAM budget across all cameras in MiB (`64..=8192`, default `512`).
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u32,
    /// Minimum free disk space safety floor in MiB (`256..=65536`, default `2048`).
    #[serde(default = "default_min_free_disk_mb")]
    pub min_free_disk_mb: u32,
    /// Capture resolution profile (`Native`, `P720`, `P540`).
    #[serde(default)]
    pub capture_profile: ReplayCaptureProfile,
    /// Intra-frame JPEG quality (`50..=95`, default `82`).
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
    /// Slow-motion frame synthesis mode.
    #[serde(default)]
    pub slow_mo_mode: ReplaySlowMoMode,
    /// Replay playback audio behavior.
    #[serde(default)]
    pub audio_mode: ReplayAudioMode,
    /// Default playback speed assigned to newly marked events (`0.10..=1.00`, default `0.50`).
    #[serde(default = "default_event_speed")]
    pub default_speed: f32,
    /// Default quick-mark clip length in seconds (`2..=120`, default `10`).
    #[serde(default = "default_quick_mark_seconds")]
    pub default_clip_seconds: u32,
    /// Transition used when bringing Replay onto Main Program (`Cut`, `Fade`, `Stinger1..4`, etc.).
    #[serde(default = "default_replay_transition")]
    pub transition_in: TransitionKind,
    /// Duration in ms for `transition_in` (`0..=10_000`, default `500`; ignored for `Cut`, uses stinger config if `0`).
    #[serde(default = "default_replay_transition_ms")]
    pub transition_in_ms: u32,
    /// Transition used when returning from Replay back to the live Program input.
    #[serde(default = "default_replay_transition")]
    pub transition_out: TransitionKind,
    /// Duration in ms for `transition_out` (`0..=10_000`, default `500`).
    #[serde(default = "default_replay_transition_ms")]
    pub transition_out_ms: u32,
    /// Automatically transition back to the remembered live input when an on-air Replay event/playlist finishes.
    #[serde(default = "default_true")]
    pub auto_return_to_live: bool,
    /// Crossfade duration in ms between sequential events during highlight playlist playback (`0..=2000`, default `250`).
    #[serde(default = "default_playlist_crossfade_ms")]
    pub playlist_crossfade_ms: u32,
}
```
Validation rules (`ReplayConfig::validate()`):
- `buffer_seconds` in `5..=600`.
- `max_memory_mb` in `64..=8192`.
- `min_free_disk_mb` in `256..=65536`.
- `jpeg_quality` in `50..=95`.
- `default_speed` finite and in `0.10..=1.00`.
- `default_clip_seconds` in `2..=120`.
- `transition_in_ms <= 10_000`, `transition_out_ms <= 10_000`, `playlist_crossfade_ms <= 2_000`.
- No duplicate non-`None` `InputId` in `camera_inputs`.
- Assigned `camera_inputs` must exist in `StudioState::inputs` and must NOT be `InputKind::Replay` (prevent self-capture feedback).
- When `storage_mode == Disk`, `storage_directory` must be non-empty when starting recording (may be empty in idle default config).

Event & Channel state types:
```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayEvent {
    pub id: ReplayEventId,
    pub name: String,
    /// Event bank / highlight playlist index (`0..MAX_REPLAY_BANKS`, UI shows `B1..B8`).
    #[serde(default)]
    pub bank: u8,
    /// Clip start timestamp on the rolling timeline in milliseconds.
    pub mark_in_ms: u64,
    /// Clip end timestamp on the rolling timeline in milliseconds (`mark_out_ms > mark_in_ms`).
    pub mark_out_ms: u64,
    /// Preferred camera angle index (`0..MAX_REPLAY_CAMERAS`).
    #[serde(default)]
    pub default_camera: u8,
    /// Cameras that had buffered video during this event window.
    #[serde(default = "default_enabled_cameras")]
    pub enabled_cameras: [bool; MAX_REPLAY_CAMERAS],
    /// Playback speed (`0.10..=1.00`).
    #[serde(default = "default_event_speed")]
    pub speed: f32,
    #[serde(default)]
    pub favorite: bool,
    /// Capture wall/timeline timestamp when marked.
    #[serde(default)]
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayChannelState {
    pub channel: ReplayChannel,
    pub playing: bool,
    /// When true, playhead tracks the live rolling buffer edge.
    pub live_follow: bool,
    pub looping: bool,
    /// Active camera angle (`0..MAX_REPLAY_CAMERAS`).
    pub active_camera: u8,
    /// Current playback speed (`0.10..=1.00`).
    pub speed: f32,
    /// Current timeline position in milliseconds.
    pub position_ms: u64,
    /// Currently loaded single event, if any.
    pub active_event_id: Option<ReplayEventId>,
    /// Currently playing highlight bank (`0..MAX_REPLAY_BANKS`), if running a bank playlist.
    pub active_playlist_bank: Option<u8>,
    /// Index inside the active bank playlist.
    pub active_playlist_index: usize,
    /// If true, when playback completes, core automatically transitions Main Program back to `return_input_id`.
    pub auto_return_armed: bool,
    /// Monotonic counter bumped on explicit seek/step/load/play actions so `ReplaySource` reacts immediately.
    pub transport_seq: u64,
    /// Last discrete frame-step request (`-1`, `+1`, etc.) consumed per `transport_seq`.
    pub pending_step_frames: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReplayRuntimeStatus {
    pub buffer_start_ms: u64,
    pub buffer_end_ms: u64,
    pub captured_frames: [u64; MAX_REPLAY_CAMERAS],
    pub dropped_frames: [u64; MAX_REPLAY_CAMERAS],
    pub storage_used_bytes: u64,
    pub storage_limit_bytes: u64,
    pub last_error: Option<String>,
    pub export_in_progress: bool,
    pub last_export_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayState {
    #[serde(default)]
    pub config: ReplayConfig,
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub selected_channel: ReplayChannel,
    #[serde(default)]
    pub selected_bank: u8,
    /// Pending Mark In timestamp (ms) awaiting `MarkOut`.
    #[serde(default)]
    pub pending_mark_in_ms: Option<u64>,
    /// Remembered live Program input on `MixId::Main` before Replay transitioned on air.
    #[serde(default)]
    pub return_input_id: Option<InputId>,
    #[serde(default = "default_channels")]
    pub channels: [ReplayChannelState; 2],
    /// Ephemeral events captured during the current rolling session (not persisted as dead pointers in presets).
    #[serde(default)]
    pub events: Vec<ReplayEvent>,
    /// Ephemeral telemetry reported by `openmix-video`.
    #[serde(default)]
    pub runtime: ReplayRuntimeStatus,
}
```
Preset persistence (`ReplayPreset` in `openmix-core/src/preset.rs`):
- Persist `config: ReplayConfig`, `selected_channel: ReplayChannel`, `selected_bank: u8` on `StudioPreset` (`#[serde(default)] pub replay: ReplayPreset`).
- Do **not** persist ephemeral rolling `events`, `recording`, `pending_mark_in_ms`, or `runtime` in `StudioPreset`.
- Update `check_input_refs` to validate `replay.config.camera_inputs`, and clean up `camera_inputs` + `return_input_id` automatically when an input is removed (`RemoveInput`).
- Update `visit_floats` to canonicalize `replay.config.default_speed`.

### 1.3 Core Commands & Events (`crates/openmix-core/src/command.rs`, `crates/openmix-core/src/event.rs`)

Add `CoreCommand` variants (dispatched in new `crates/openmix-core/src/engine/replay.rs` added to `ROUTES`):
- `SetReplayConfig { config: ReplayConfig }`
- `SetReplayRecording { active: bool }`
- `SelectReplayChannel { channel: ReplayChannel }`
- `SelectReplayBank { bank: u8 }`
- `ReplayMarkIn { at_ms: Option<u64> }` (defaults to `runtime.buffer_end_ms`)
- `ReplayMarkOut { at_ms: Option<u64>, name: Option<String>, bank: Option<u8>, camera: Option<u8>, speed: Option<f32> }`
- `ReplayMarkCancel`
- `ReplayMarkLastSeconds { seconds: u32, name: Option<String>, bank: Option<u8>, camera: Option<u8>, speed: Option<f32> }`
- `UpdateReplayEvent { id: ReplayEventId, name: Option<String>, bank: Option<u8>, mark_in_ms: Option<u64>, mark_out_ms: Option<u64>, default_camera: Option<u8>, speed: Option<f32>, favorite: Option<bool> }`
- `RemoveReplayEvent { id: ReplayEventId }`
- `ClearReplayBank { bank: u8 }`
- `ReorderReplayEvent { id: ReplayEventId, target_index_in_bank: usize }`
- `ReplayChannelPlay { channel: ReplayChannel }`
- `ReplayChannelPause { channel: ReplayChannel }`
- `ReplayChannelTogglePlayPause { channel: ReplayChannel }`
- `ReplayChannelStop { channel: ReplayChannel, return_to_live: bool }`
- `ReplayChannelSetSpeed { channel: ReplayChannel, speed: f32 }`
- `ReplayChannelSelectCamera { channel: ReplayChannel, camera: u8 }`
- `ReplayChannelSeek { channel: ReplayChannel, position_ms: u64 }`
- `ReplayChannelJumpRelative { channel: ReplayChannel, delta_ms: i64 }`
- `ReplayChannelStepFrames { channel: ReplayChannel, delta_frames: i32 }`
- `ReplayChannelGoLive { channel: ReplayChannel }`
- `ReplayChannelSetLoop { channel: ReplayChannel, enabled: bool }`
- `ReplayPlayEvent { channel: ReplayChannel, event_id: ReplayEventId, camera: Option<u8>, speed: Option<f32>, to_air: bool }`
- `ReplayPlayLastEvent { channel: ReplayChannel, camera: Option<u8>, speed: Option<f32>, to_air: bool }`
- `ReplayPlayBank { channel: ReplayChannel, bank: u8, to_air: bool }`
- `ReplayTransitionToAir { channel: ReplayChannel }`
- `ReplayReturnToLive { channel: ReplayChannel }`
- `ReportReplayRuntime { status: ReplayRuntimeStatus, channel_positions_ms: [u64; 2], channel_completed: [bool; 2] }` (telemetry + completion feedback from `openmix-video`; does **not** set `preset_dirty`!)

Add `StudioEventKind::ReplayStateChanged` (and `StudioEventKind::ReplayEventMarked { event_id: ReplayEventId, bank: u8 }`).

### 1.4 Transition-to-Air & Auto-Return Semantics (`engine/replay.rs`)
1. `ReplayTransitionToAir { channel }` (or `ReplayPlayEvent`/`ReplayPlayLastEvent`/`ReplayPlayBank` with `to_air: true`):
   - Locates the `InputId` whose `source == InputSourceConfig::Replay(ReplayInputConfig { channel })`. (If none exists, returns `CoreError::Validation("no replay input configured for channel")`.)
   - If `MixId::Main`'s current `program` input is NOT an `InputKind::Replay`, stores `state.replay.return_input_id = Some(current_program)`.
   - Sets `MixId::Main`'s `preview = replay_input_id`.
   - Arms `channel_state.auto_return_armed = state.replay.config.auto_return_to_live` (when playing an event or bank).
   - Starts `config.transition_in` on `MixId::Main` (for `Stinger1..4`, if `transition_in_ms == 0`, uses the Stinger's configured `duration_ms`; otherwise uses `transition_in_ms`).
2. `ReplayReturnToLive { channel }` (or automatic trigger inside `ReportReplayRuntime` when `channel_completed[idx]` is true):
   - If `channel_state.active_playlist_bank` is active and there is a **next event** in that bank: advances `active_playlist_index += 1`, loads the next event (`mark_in_ms`, `default_camera`, `speed`, `playing = true`, bumps `transport_seq`), and continues playing!
   - Otherwise (single event ended or last event of bank ended):
     - Pauses channel (`playing = false`, clears `active_playlist_bank`).
     - If `auto_return_armed` (or explicit `ReplayReturnToLive`), checks `return_input_id` still exists in `inputs` and `MixId::Main.program == replay_input_id`: places `return_input_id` into `MixId::Main.preview` and starts `config.transition_out` (`transition_out_ms`) back to live! Clears `auto_return_armed`.

---

## 2. Rolling Multi-Camera Engine & Playback (`openmix-video`)

### 2.1 Multi-Consumer Audio Tap (`crates/openmix-video/src/iso_audio.rs`)
Upgrade `InputAudioRelay` so **multiple independent consumers** (ISO Recorder AND Instant Replay) can simultaneously read stereo 48 kHz PCM for the same `InputId` without stealing samples from each other:
- Keep existing ISO API intact (or backed by a named consumer key `AudioTapConsumer::Iso` and `AudioTapConsumer::Replay`).
- `InputAudioRelay::push(id, interleaved, rate, channels)` pushes resampled stereo 48 kHz frames into every active consumer queue registered for `id` (each bounded to `CAPACITY = 48_000` stereo frames = 1 s).
- `InputAudioRelay::register_consumer(consumer: AudioTapConsumer, id: InputId)` / `unregister_consumer(...)` / `read_consumer(consumer, id, &mut dst) -> usize`.
- Zero lock contention with `openmix-audio`'s RT thread (the relay runs on the source ingest side before `AudioInputProducer::push_interleaved`).

### 2.2 Replay Rolling Buffer & Codec (`crates/openmix-video/src/replay/`)

Module layout:
- `crates/openmix-video/src/replay/mod.rs` — `ReplayCoordinator` (shared state `Arc<ReplayHub>`, capture ingestion, eviction, telemetry reporting, clip export coordinator).
- `crates/openmix-video/src/replay/codec.rs` — Fast intra-frame encoding/decoding (`ReplayFrameCodec`: `Jpeg { quality: u8 }` using the workspace `image` crate with downscaling for `P720`/`P540`, plus `RawRgba` mode for deterministic pixel-exact tests), plus linear RGBA frame blending (`blend_rgba_frames(a, b, alpha, dst)`).
- `crates/openmix-video/src/replay/storage.rs` — Dual rolling backend:
  - **RAM Ring (`RamLaneStore`):** Per-camera `VecDeque<StoredVideoFrame>` + `VecDeque<StoredAudioChunk>` with exact byte accounting (`total_bytes`). Evicts oldest unpinned frames whenever `age > buffer_seconds` OR total bytes across all 4 cameras exceeds `max_memory_mb`.
  - **Disk Segment Store (`DiskLaneStore`):** Writes rotating `.omxr` binary segment files (`replay_cam{idx}_seg_{seq:06}.omxr`, ~5 s per segment) in `storage_directory`.
    - Clean-room `.omxr` binary layout:
      - Header: 8-byte magic `b"OMXR0001"`, `camera_index: u8`, `codec: u8`, `width: u16`, `height: u16`, `reserved: u16`.
      - Sequential chunk records: `[kind: u8 (1=Video, 2=Audio), timestamp_ms: u64 LE, payload_len: u32 LE, payload bytes...]`.
    - In-memory sparse index (`Vec<DiskFrameEntry { segment_seq, offset, len, timestamp_ms, width, height, codec }>`) enables **O(log N) binary-search random seek** with a single `SeekFrom::Start(offset)` + `read_exact`!
    - Segment rotation & pruning: closes active segment after 5 s; removes closed segments older than `buffer_seconds` **ONLY if** no pinned `ReplayEvent` overlaps `[segment_start_ms, segment_end_ms]`. Checks free space via `fs2::available_space` every segment rotation and halts recording gracefully with `last_error` if below `min_free_disk_mb`.
    - Cleans up temporary `.omxr` session segments cleanly on `Drop` / shutdown.
- `crates/openmix-video/src/replay/source.rs` — `ReplaySource` implementing `VideoSource`:
  - Driven by `ReplayChannelState` updates synced from `StudioSnapshot::replay` via `SourceControl::UpdateReplayChannel(...)` (or shared `Arc<ReplayHub>`).
  - Maintains high-precision `playhead_ms: f64` advancing by `(tick.dt_us as f64 / 1000.0) * f64::from(speed)` when `playing`, or snapping to `buffer_end_ms` when `live_follow`.
  - Handles `transport_seq` changes immediately: seeks to `position_ms`, applies `pending_step_frames` using the actual indexed frame list of `active_camera` (`prev_frame` / `next_frame`), switches `active_camera` seamlessly on the exact `playhead_ms`!
  - Decodes into a freshly acquired `FrameBufferPool` `PooledFramePlanes` (`PixelFormat::Rgba8`).
  - When `slow_mo_mode == Blend` and `playing && speed < 0.99`, decodes surrounding frames `(frame_a, frame_b)` (caching the last 2 decoded frames so consecutive slow-mo ticks do **0 extra JPEG decodes** until crossing a frame boundary!) and computes linear blend `alpha = (playhead_ms - t_a) / (t_b - t_a)`.
  - **Audio Playback:** Obtains `AudioIngestStream` via `audio.attach_input_ingest(input_id, 48_000, 2)`.
    - `MuteInSlowMo`: pushes synchronized 48 kHz PCM when `playing && speed >= 0.99`; pushes silence (or skips) during slow-motion/paused.
    - `TimeScaled`: linearly resamples captured 48 kHz PCM according to `speed` so audio follows slow-motion smoothly.
    - `Muted`: silent.
  - Detects when `playhead_ms >= active_event.mark_out_ms`:
    - If `looping` (and not running a bank playlist), wraps back to `mark_in_ms`.
    - Otherwise sets `channel_completed` flag for `Coordinator` to report via `CoreCommand::ReportReplayRuntime`.
  - When no frame is buffered yet for the selected camera, renders a clean dark slate frame (never stalls the compositor).
- `crates/openmix-video/src/replay/export.rs` — Async Clip Export:
  - Triggered via `VideoCommand::ExportReplayClip { event_id, camera, speed, output_path }`.
  - Spawns a bounded background thread (at most 1 concurrent export) that reads the pinned `[mark_in_ms, mark_out_ms]` video & audio frames from `ReplayHub`, applies `speed` + `slow_mo_mode`, and encodes an `.mp4` / `.mkv` / `.mov` file via `FfmpegCliBackend` (reusing OpenMix's hardware/software H.264 encoder pipeline!).
  - Emits `VideoEvent::ReplayExportFinished { event_id, path }` or `VideoEvent::ReplayExportFailed { event_id, error }` and updates `ReplayRuntimeStatus`.

### 2.3 `VideoEngine` Integration (`crates/openmix-video/src/engine.rs`, `config.rs`, `error.rs`)
- `Coordinator` owns `replay: ReplayCoordinator` (with dedicated background encode worker pool so JPEG encoding of up to 4 cameras NEVER blocks `"openmix-vid-coord"`!).
  - On each `Coordinator::tick(tick, snapshot)`:
    - Syncs `snapshot.replay` config, `recording` flag, pinned event time windows, and channel states into `ReplayCoordinator`.
    - When `snapshot.replay.recording` is true:
      - For each configured camera slot `0..4` with `Some(input_id)`, grabs `sources.get(&input_id)?.worker.frame.load_full()` (zero-copy `Arc<VideoFrame>` clone) + reads stereo PCM from `InputAudioRelay::read_consumer(AudioTapConsumer::Replay, input_id, ...)` and submits `(camera_idx, capture_ms, frame, pcm)` to `ReplayCoordinator`'s bounded non-blocking ingest channel (incrementing `dropped_frames[cam]` if the encoder worker falls behind rather than stalling the studio tick!).
    - Periodically (every ~100 ms, or immediately when a channel completes an event) sends `CoreCommand::ReportReplayRuntime { status, channel_positions_ms, channel_completed }` to `StudioEngine`.
- `VideoCommand::ExportReplayClip { event_id: ReplayEventId, camera: u8, speed: f32, output_path: PathBuf }`.
- `VideoEvent::ReplayExportFinished { event_id: ReplayEventId, path: PathBuf }` & `VideoEvent::ReplayExportFailed { event_id: ReplayEventId, reason: String }`.

---

## 3. Control Plane, API, Shortcuts & Web Controller (`openmix-app`, `openmix-api`)

### 3.1 `openmix-app` Wiring
- Add `ReplayControlAction::ExportClip { event_id, camera, speed, output_path }` to `openmix_api::CommandSink` (same clean pattern as `dispatch_call_action`!), implemented in `Gateway` by forwarding `VideoCommand::ExportReplayClip` to `VideoEngine`.
- Handle `VideoEvent::ReplayExportFinished` / `ReplayExportFailed` in `Actor` to emit user-facing UI notices.
- Add headless end-to-end integration test in `openmix-app/tests/e2e_studio.rs` (or `e2e_replay.rs`) verifying:
  - 4 synthetic inputs feeding Replay buffer -> recording -> Mark Last 5s -> Replay Channel A playback at `0.5x` -> angle switch Cam 1 -> Cam 2 -> Transition to Air (including Stinger) -> auto-return to live.

### 3.2 `openmix-api` Shortcuts & Functions (`Category::Replay`)
Register in `crates/openmix-api/src/functions/catalog.rs` and dispatch in `crates/openmix-api/src/functions/replay.rs`:
- `ReplayStartRecording`, `ReplayStopRecording`, `ReplayToggleRecording`
- `ReplayMarkIn`, `ReplayMarkOut`, `ReplayMarkInOut` (`Value` = seconds, default config `default_clip_seconds`), `ReplayMarkCancel`
- `ReplayPlay`, `ReplayPause`, `ReplayPlayPause`, `ReplayStop`
- `ReplayPlayLastEvent`, `ReplayPlayLastEventToOutput`
- `ReplayPlayEventByIndex` (`Value` = 1-based index in selected bank), `ReplayPlayEventByIndexToOutput`
- `ReplayPlayAllEvents`, `ReplayPlayAllEventsToOutput`
- `ReplaySetSpeed` (`Value` = `0.10..=1.00`), `ReplayChangeSpeed` (`Value` = delta)
- `ReplaySelectCamera` (`Value` = `1..=4`)
- `ReplayJumpFrames` (`Value` = signed frames), `ReplayJumpSeconds` (`Value` = signed seconds), `ReplayLive`
- `ReplaySelectBank` (`Value` = `1..=8`), `ReplaySelectChannel` (`Value` = `A` or `B`)
- `ReplayTransitionToAir`, `ReplayReturnToLive`

### 3.3 Native REST Endpoints (`crates/openmix-api/src/http/replay.rs`)
- `GET /api/v1/replay` — returns current `ReplayState` JSON.
- `POST /api/v1/replay/config` — updates `ReplayConfig`.
- `POST /api/v1/replay/recording` — `{"active": true|false}`.
- `POST /api/v1/replay/mark` — `{"action": "in"|"out"|"last_seconds"|"cancel", "seconds"?, "camera"?, "bank"?, "name"?, "speed"?}`.
- `GET /api/v1/replay/events` — lists all events (optional `?bank=1..8` query filter).
- `POST /api/v1/replay/events/{id}` — updates event metadata/trim/speed/camera/bank/favorite.
- `DELETE /api/v1/replay/events/{id}` — deletes an event.
- `POST /api/v1/replay/banks/{bank}/clear` — clears all events in bank `1..=8`.
- `POST /api/v1/replay/channel/{channel}/transport` — unified transport endpoint (`action`: `play` | `pause` | `toggle` | `stop` | `seek` | `jump_relative` | `step_frames` | `live` | `speed` | `camera` | `loop` | `play_event` | `play_last` | `play_bank` | `to_air` | `return_to_live`).
- `POST /api/v1/replay/events/{id}/export` — triggers clip export (validating `output_path` against path-traversal / sandboxed export directory when configured).

REST requests number banks from 1 to 8 and cameras from 1 to 4. Channel paths accept `A` or `B` case-insensitively. Replay state and event responses serialize the core types with zero-based indices.

Transport requests use `position_ms` for `seek`, `delta_ms` for `jump_relative`, `delta_frames` for `step_frames`, and `enabled` for `loop`. `stop` accepts `return_to_live`. `play_event` takes `event_id`, and `play_bank` takes `bank`. The three event and bank playback actions accept `to_air`; single-event playback also accepts `camera` and `speed`.

Export accepts `output_path` with an MP4, MKV, or MOV extension and returns HTTP 202 when queued. Optional `camera` and `speed` default to the event values. Relative paths resolve under the configured Replay storage directory, or under the server's working directory when no directory is configured.

### 3.4 XML Snapshot & Web Controller (`src/xml/snapshot.rs`, `src/http/controller.html`)
- Add compact `<replay recording="true|false" channel="A" bank="1" events="3" bufferMs="45000" />` element to legacy XML snapshot.
- Add bilingual (`PT-BR` / `EN`) **Replay** tab (`data-view="replay"`) in `controller.html` (maintaining strict dynamic SHA-256 CSP, zero external dependencies):
  - Recording toggle + live buffer timer badge.
  - Quick Mark bar (`-5s`, `-10s`, `-20s`, `Mark In`, `Mark Out`).
  - Camera angle bar (`Cam 1`..`Cam 4`) + Speed preset bar (`0.25x`, `0.50x`, `0.75x`, `1.00x`).
  - Transport bar (`Play/Pause`, `Live`, `Last -> AIR`, `Bank -> AIR`, `Return Live`).
  - Bank tabs (`B1..B8`) + event list with tap-to-play & tap-to-AIR.

---

## 4. GPU Preview & Desktop Studio UI (`openmix-compositor`, `openmix-ui`)

### 4.1 Full-Resolution Replay Preview (`openmix-compositor/src/gpu/mod.rs`)
- Extend `SurfaceTarget::Input(id)` publication so **Replay** inputs (`InputKind::Replay`) also publish their full-resolution normalized RGBA GPU texture (zero-copy `SharedTextureHandle`) alongside Title planes, enabling a crisp live GPU preview inside the Desktop Replay Controller without any extra CPU readback!

### 4.2 Desktop Studio UI (`openmix-ui`)
All labels must be 100% ASCII (zero missing-glyph boxes) with vector-painted status indicators.
- **`AddInput` dialog (`src/dialogs/add.rs`):** Add **`Replay`** category group with `Channel A` / `Channel B` selector.
- **Top Bar (`src/app.rs`):** Add **`Replay`** button alongside `Data`, `Shortcuts`, `Settings` (with vector red dot when `snapshot.replay.recording` is true, opening `ActiveModal::ReplayController`).
- **Footer Transport (`src/app.rs`):** Add compact Replay status pill when recording or on air (clicking opens `ActiveModal::ReplayController`).
- **`FileDialogKind` (`src/backend.rs`):** Add `SelectReplayDirectory` and `ExportReplayClip { event_id, camera, speed }`.
- **`ActiveModal::ReplayController` (`src/dialogs/replay.rs`):**
  1. **Header Strip:** Channel selector (`Channel A` / `Channel B`), **`Start Buffer` / `Stop Buffer`** button, live buffer gauge (`45.2s / 60s`, storage MB, dropped frames counter), quick **"Add Replay A Input"** CTA if no Replay input is in the rack yet, and **`Settings`** toggle.
  2. **Collapsible Settings Panel:**
     - 4 Camera Input dropdowns (`Cam 1`..`Cam 4`, filtering out `InputKind::Replay`).
     - Storage Mode (`RAM` / `Disk`) + Directory picker (`SelectReplayDirectory`), Buffer Duration (`5..600 s`), RAM Limit (`64..8192 MB`), Capture Profile (`Native` / `720p` / `540p`), JPEG Quality (`50..95`), Slow-Mo Mode (`Blend` / `Nearest`), Audio Mode (`Mute in Slow-Mo` / `Time-Scaled` / `Muted`).
     - Transitions: `Transition In` & `Transition Out` dropdowns (including `Cut`, `Fade`, `Wipe`, `Slide`, `Stinger 1..4`) + duration ms, `Auto Return to Live` checkbox, `Default Speed` & `Quick Clip Seconds`.
  3. **Live Monitor & Multi-Angle Strip:**
     - Full-res GPU preview (`SurfaceTarget::Input(replay_input_id)`) with crisp vector HUD badge (`PLAY` / `PAUSE` / `LIVE` / `ON AIR`, `CAM 1..4`, `0.50x`, `MM:SS.d`).
     - Interactive Scrub Timeline across `[buffer_start_ms .. buffer_end_ms]` showing active event span, pending Mark In marker, and click/drag playhead seeking.
     - 4 clickable Camera Angle tiles (`Cam 1`..`Cam 4`) displaying live `SurfaceTarget::InputThumbnail(cam_input_id)` with active border highlight.
  4. **Transport, Speed & Mark Deck:**
     - Marks: `Mark In`, `Mark Out`, `Cancel`, `-5s`, `-10s`, `-20s`.
     - Transport: `-1f`, `Play / Pause`, `+1f`, `Live`, `Loop`, **`Replay -> AIR`**, **`Return Live`**.
     - Speed: `0.25x`, `0.50x`, `0.75x`, `1.00x` preset buttons + slider (`0.10x`–`1.00x`).
  5. **Highlight Banks & Events Table:**
     - Bank tabs `B1`..`B8`, **`Play Bank -> AIR`**, **`Clear Bank`**.
     - Event rows: inline rename, duration, camera badge (`C1..C4`), speed selector, trim `-0.5s`/`+0.5s` (In/Out), `Play`, `AIR`, `Export MP4`, `Delete`.

---

## 5. Verification & Acceptance Criteria

1. **Workspace Gates:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`openmix-audio --features wasapi-backend`, `cpal-backend`, `openmix-ui --features desktop`), and all unit/integration tests green on Windows and Ubuntu CI.
2. **Core Determinism & Backward Compatibility:** Existing `v0.1`–`v0.4` presets deserialize cleanly with `ReplayPreset::default()`; `ReplayConfig::validate()` rejects invalid ranges and self-referential Replay cameras; Stinger transition-in and auto-return-to-live work deterministically.
3. **Rolling Buffer & Slow-Motion Accuracy:**
   - RAM mode enforces `max_memory_mb` & `buffer_seconds` eviction while pinning saved events.
   - Disk mode writes valid `.omxr` segments, seeks accurately across rotated segments, prunes expired unpinned segments, and cleans up on shutdown.
   - Multi-consumer `InputAudioRelay` delivers identical 48 kHz stereo PCM concurrently to both ISO Recorder and Replay without sample starvation.
   - Slow-motion `0.25x` / `0.50x` advances playhead accurately, blends adjacent frames cleanly in `Blend` mode, switches camera angles mid-playback with zero stall, and exports a valid playable MP4 verified by `ffprobe`.
4. **API, Web Controller & Desktop UI:** All `/api/v1/replay/*` endpoints, 20+ Replay shortcut functions, Web Controller `Replay` tab (strict CSP), and Desktop `ReplayController` modal pass automated tests and visual QA.
