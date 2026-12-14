# Spec 11 — Animated Titles, Graphics & Live Data Sources (`v0.4.0`)

- **Document ID:** `SPEC-11`
- **Crates:** `openmix-core`, `openmix-video`, `openmix-api`, `openmix-ui`, `openmix-app`
- **Status:** Active (`v0.4.0` Milestone — Issue `#7`)
- **License:** Apache-2.0 (100% Original Clean-Room Design)
- **Target Rust Edition:** 2024 (`#![forbid(unsafe_code)]`, `clippy::pedantic` clean, `missing_debug_implementations` clean)

---

## 0. Scope & Clean-Room Invariants

`v0.4.0` upgrades OpenMix's static SVG `TitleSource` into a full broadcast animated graphics and live data system:

1. **Zero Proprietary Assets or External Runtimes:** All built-in graphics templates are original Apache-2.0 vector SVG templates rendered in pure Rust via `resvg`/`usvg`/`tiny-skia` (`AlphaMode::Premultiplied`, pooled `FrameBufferPool`). No proprietary templates, fonts, or external browser binaries are required.
2. **All Features Unconditionally Enabled:** Every built-in template, custom `.svg` template, animation mode, live data source type (JSON, CSV, HTTP, WebSocket), field binding, and built-in Title Editor capability is available to all users without limits or gating.
3. **Backward-Compatible Presets (`PRESET_SCHEMA_VERSION = 1`):** All new fields on `InputRecord`/`InputPreset`, `InputDynamicFields`, `StudioSnapshot`, and `StudioPreset` use `#[serde(default)]` so every `v0.1`–`v0.3` JSON/TOML preset loads without migration failure.
4. **Zero-Waste Idle Rendering & 60 fps Motion:** Static `Hold` titles rasterize once and reuse their pooled `Arc<VideoFrame>` (zero per-frame CPU overhead when idle). Animated phases (`Intro`, `Outro`, scrolling ticker, live clock/countdown) rasterize smoothly on the source worker thread without ever blocking the control plane, audio RT callback, or GPU compositor.
5. **Security & Redaction:** Custom `.svg` image bindings remain sandboxed against path traversal outside the template directory (unless explicitly an absolute path chosen by the operator); HTTP/WebSocket data source headers/secrets are redacted in `Debug`, logs, snapshots, and API responses (`[REDACTED]`), with strict response size and timeout bounds.

---

## 1. Domain Model (`openmix-core`)

### 1.1 Title Configuration, Style, Visibility & Animation (`crates/openmix-core/src/title.rs`)

Extend `InputDynamicFields` (keeping `#[serde(default)]` on new fields for preset compatibility):
- `text: BTreeMap<String, String>` (existing)
- `image: BTreeMap<String, String>` (existing)
- `color: BTreeMap<String, [u8; 4]>` (existing)
- `#[serde(default)] pub hidden_fields: BTreeSet<String>` — field keys hidden in rendered output (`opacity="0"` / `display="none"`), enabling `SetTextVisible`, `SetTextVisibleOn`, `SetTextVisibleOff`, and `SetImageVisible` in `openmix-api`.

Add per-input `TitleConfig` stored on `InputRecord` and `InputPreset` as `#[serde(default)] pub title_config: TitleConfig`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitleAnimationKind {
    None,
    Fade,
    #[default]
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    ScalePop,
    WipeLeft,
    WipeRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitleEasing {
    Linear,
    #[default]
    EaseOutCubic,
    EaseInOutCubic,
    BackOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TitlePlaybackPhase {
    Hidden,
    Intro,
    #[default]
    Hold,
    Outro,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleAnimationConfig {
    pub intro_kind: TitleAnimationKind,
    pub outro_kind: TitleAnimationKind,
    pub easing: TitleEasing,
    /// Intro duration in ms (`0..=5000`, default `450`).
    pub intro_ms: u32,
    /// Outro duration in ms (`0..=5000`, default `350`).
    pub outro_ms: u32,
    /// Automatically play `Intro` when brought onto an Overlay or Program, and `Outro` on transition out.
    pub auto_animate_on_air: bool,
    /// Horizontal scrolling speed in px/sec for ticker templates (`0.0..=600.0`, default `110.0`).
    pub ticker_speed_px_per_sec: f32,
    /// When true, freezes animation/ticker rendering (`PauseRender` / `ResumeRender`).
    pub render_paused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleTypographyConfig {
    /// Optional font family override (empty = template default / system sans-serif).
    pub font_family: String,
    /// Font size multiplier (`0.5..=2.0`, default `1.0`).
    pub font_scale: f32,
    /// Normalized horizontal offset (`-0.5..=0.5`, default `0.0`).
    pub offset_x: f32,
    /// Normalized vertical offset (`-0.5..=0.5`, default `0.0`).
    pub offset_y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TitleConfig {
    pub animation: TitleAnimationConfig,
    pub typography: TitleTypographyConfig,
    /// Monotonic command counter incremented whenever an explicit animation trigger is issued.
    #[serde(default)]
    pub trigger_seq: u64,
    /// Desired animation action associated with `trigger_seq`.
    #[serde(default)]
    pub desired_phase: TitlePlaybackPhase,
}
```
Validation rules (`TitleConfig::validate()`):
- `intro_ms <= 5_000`, `outro_ms <= 5_000`.
- `ticker_speed_px_per_sec` finite and in `0.0..=600.0`.
- `font_scale` finite and in `0.5..=2.0`.
- `offset_x`, `offset_y` finite and in `-0.5..=0.5`.
- `font_family.len() <= 128` and no XML control characters (`<`, `>`, `"`, `'`, `&`).

### 1.2 Live Data Sources & Field Bindings (`crates/openmix-core/src/data.rs`)

New typed ID `DataSourceId(Uuid)` (serializes as hyphenated UUID string, identical to `InputId`).

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DataSourceKind {
    JsonFile {
        path: String,
        /// Polling fallback interval in ms (`100..=60_000`, default `500`).
        poll_interval_ms: u32,
    },
    CsvFile {
        path: String,
        /// Single-byte ASCII delimiter (default `','`).
        delimiter: char,
        has_header: bool,
        /// Polling fallback interval in ms (`100..=60_000`, default `500`).
        poll_interval_ms: u32,
    },
    HttpJson {
        url: String,
        /// Polling interval in ms (`250..=300_000`, default `2_000`).
        poll_interval_ms: u32,
        /// Optional HTTP request headers (e.g., `Authorization`, `X-API-Key`).
        /// Redacted in API/UI snapshots and Debug output.
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    WebSocketJson {
        url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DataBindingTargetKind {
    #[default]
    Text,
    Color,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataFieldBinding {
    pub input_id: InputId,
    pub field_name: String,
    pub target_kind: DataBindingTargetKind,
    pub source_id: DataSourceId,
    /// JSON path (e.g. `home.score`, `items[0].title`, `$.clock`) or CSV column name/index.
    pub selector: String,
    /// Optional format template where `{value}` is replaced by the resolved string (empty = raw value).
    #[serde(default)]
    pub format_template: String,
    /// Fallback value if selector is missing or source has not delivered data yet.
    #[serde(default)]
    pub fallback: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DataSourceHealth {
    #[default]
    Idle,
    Active,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceRecord {
    pub id: DataSourceId,
    pub name: String,
    pub enabled: bool,
    pub kind: DataSourceKind,
    /// Zero-based selected row index for CSV tables or JSON top-level arrays.
    #[serde(default)]
    pub selected_row: usize,
    /// Ephemeral runtime telemetry (not persisted in preset).
    #[serde(skip)]
    pub health: DataSourceHealth,
    #[serde(skip)]
    pub row_count: usize,
    #[serde(skip)]
    pub last_updated_ms: Option<u64>,
    /// Bounded preview of the latest flattened key -> value map (max 64 entries, values truncated to 256 chars) for Editor/API inspection.
    #[serde(skip)]
    pub preview_fields: BTreeMap<String, String>,
    /// Monotonic manual refresh counter.
    #[serde(skip)]
    pub refresh_seq: u64,
}
```
Persisted in `StudioPreset` as:
```rust
#[serde(default)]
pub data_sources: Vec<DataSourcePreset>,
#[serde(default)]
pub data_bindings: Vec<DataFieldBinding>,
```
And exposed in `StudioSnapshot` as:
```rust
#[serde(default)]
pub data_sources: Vec<DataSourceRecord>,
#[serde(default)]
pub data_bindings: Vec<DataFieldBinding>,
```
Note: `DataSourcePreset` omits runtime health/preview fields AND omits sensitive header values only when redacted in public API views (in local presets, headers are persisted as configured; `DataSourceRecord::redacted_for_api()` masks any header whose lowercase key contains `auth`, `token`, `key`, `secret`, or `cookie` with `"[REDACTED]"`).

### 1.3 New `CoreCommand` Variants (`openmix-core`)

1. **Title Control:**
   - `SetInputFieldVisibility { id: InputId, field_name: String, visible: bool }`
   - `SetTitleConfig { id: InputId, config: TitleConfig }`
   - `TriggerTitleAnimation { id: InputId, phase: TitlePlaybackPhase }` (increments `trigger_seq`, updates `desired_phase`)
   - `SetTitleRenderPaused { id: InputId, paused: bool }` (backs `PauseRender` / `ResumeRender`)
2. **Data Sources & Bindings:**
   - `UpsertDataSource { source: DataSourcePreset }` (adds new or updates existing `DataSourceId`; validates URL scheme `http://`/`https://` or `ws://`/`wss://`, poll bounds, non-empty name/path)
   - `RemoveDataSource { id: DataSourceId }` (also cleans up orphaned bindings referencing `id`)
   - `SetDataSourceRow { id: DataSourceId, row: usize }`
   - `StepDataSourceRow { id: DataSourceId, delta: isize }` (clamps safely to `0..row_count.saturating_sub(1)`, wrapping disabled by default)
   - `RequestDataSourceRefresh { id: DataSourceId }` (increments `refresh_seq`)
   - `ReportDataSourceStatus { id: DataSourceId, health: DataSourceHealth, row_count: usize, last_updated_ms: Option<u64>, preview_fields: BTreeMap<String, String> }` (internal runtime feedback)
   - `UpsertDataBinding { binding: DataFieldBinding }` (replaces any existing binding targeting the same `(input_id, field_name, target_kind)`)
   - `RemoveDataBinding { input_id: InputId, field_name: String, target_kind: DataBindingTargetKind }`
   - `ApplyDynamicFieldBatch { updates: Vec<DynamicFieldUpdate> }` (optional atomic batch update from live data feeds to avoid flooding the command queue when multiple fields update in a single JSON/CSV tick)

Removing an input (`CoreCommand::RemoveInput`) MUST also remove any `data_bindings` referencing that `InputId`.

---

## 2. Animated Title Rendering Engine (`openmix-video`)

### 2.1 Built-in Broadcast Templates (`crates/openmix-video/src/title.rs`)

Modularize title logic out of `visual.rs` into `crates/openmix-video/src/title.rs` (re-exporting `TitleSource` from `openmix-video`) and provide **6 original Apache-2.0 broadcast templates** with structured metadata (`BuiltinTitleTemplate` registry discoverable by UI & API):

1. `builtin://lower-third-clean` — **Lower Third (Clean):** Modern broadcast lower-third with accent vertical bar, `headline` (main title), `subtitle` (role/secondary line), `accent` color, `background` color, `text_color`. Staggered intro (`bar` -> `panel` -> `headline` -> `subtitle`).
2. `builtin://lower-third-accent` — **Lower Third (Split Pill):** Dual-tone news/interview lower third with `badge` tag (`LIVE` / `GUEST`), `headline`, `subtitle`, `accent`, `background`, `text_color`.
3. `builtin://scoreboard` — **Broadcast Scoreboard:** Top-left/top-center sports bug with `home_team`, `home_score`, `away_team`, `away_score`, `clock` (period/timer), `home_color`, `away_color`, `accent`.
4. `builtin://breaking-ticker` — **Breaking News Ticker:** Bottom full-width animated scrolling ticker bar with fixed left label `badge` (`BREAKING`), continuously scrolling `headline` text (`data-openmix-ticker="headline"`), `accent`, `background`, `text_color`.
5. `builtin://corner-bug` — **Corner Bug / Channel ID:** Top-right compact pill with `headline` (`LIVE`), optional `subtitle` (clock `{{clock:HH:MM}}`), `accent`, `background`.
6. `builtin://full-slate` — **Full Screen Slate:** Centered broadcast slate with `headline`, `subtitle`, `footer`, `accent`, `background`, `text_color`.

Also expose a public template inspection helper:
```rust
pub fn inspect_title_template(template_path: &str) -> Result<TitleTemplateSchema, VideoError>
```
returning discovered field names (`text_fields`, `color_fields`, `image_fields`, default values, and `has_ticker: bool`) by parsing `data-openmix-text`, `data-openmix-fill`, `data-openmix-image`, `data-openmix-ticker`, and `{{token}}` placeholders in both built-in and custom `.svg` files!

### 2.2 SVG Data Attributes & Animation Engine

`bind_svg` & animation renderer supports:
- `data-openmix-text="<key>"` — replaces text node contents (XML-escaped) and expands built-in dynamic macros (`{{clock:HH:MM:SS}}`, `{{clock:HH:MM}}`, `{{date:YYYY-MM-DD}}`).
- `data-openmix-fill="<key>"` — sets `fill` hex + `fill-opacity`.
- `data-openmix-image="<key>"` — binds local PNG/JPEG/WebP or `data:image/` href (rejecting `..` traversal when relative to template directory).
- `data-openmix-field="<key>"` or any `data-openmix-{text,fill,image}="<key>"` — if `<key>` is present in `fields.hidden_fields`, injects `display="none"` on that element.
- `data-openmix-delay-ms="<u32>"` — optional per-element stagger delay during `Intro` (and reverse stagger during `Outro`).
- `data-openmix-ticker="<key>"` — renders horizontal continuous marquee translation wrapped seamlessly across viewport width according to `elapsed_s * ticker_speed_px_per_sec` inside an SVG `<clipPath>`.
- **Typography & Position Overrides:**
  - `font_family` (non-empty) overrides `font-family` on `<text>` elements.
  - `font_scale != 1.0` scales `font-size` attributes cleanly.
  - `offset_x`, `offset_y` wrap the root graphic group in a `translate(dx, dy)` transform (in SVG viewBox units).
- **Intro / Outro Motion Curves:**
  - Evaluated purely as a function of normalized progress `t in [0.0, 1.0]` using `TitleEasing` (`Linear`, `EaseOutCubic`, `EaseInOutCubic`, `BackOut`).
  - Supported `TitleAnimationKind` transforms applied via SVG root/staggered group `transform` + `opacity` (and SVG `<clipPath>` rect for `WipeLeft` / `WipeRight`):
    - `None`: instant show/hide.
    - `Fade`: opacity `0 -> 1`.
    - `SlideLeft` / `SlideRight` / `SlideUp` / `SlideDown`: translate from off-edge offset + opacity ramp.
    - `ScalePop`: scale `0.82 -> 1.0` around element/viewBox center + opacity ramp.
    - `WipeLeft` / `WipeRight`: animated horizontal clip rect revealing/concealing the graphic.
- **Idle Caching & Performance Invariant:**
  - When `phase == Hold` AND the template has no ticker AND no live clock macro (`{{clock:...}}`), `poll_frame` MUST reuse `self.frame.clone()` with **zero** re-rasterization until `fields` or `title_config` changes or a new animation trigger arrives.
  - When `phase == Hidden`, `TitleSource` caches and returns a single transparent pooled frame (`[0; width*height*4]`, zero re-rasterization per tick).
  - When `render_paused == true`, animation time does not advance and the current cached frame is held.
  - Target performance: `>= 60 fps` continuous animated rasterization at 720p/1080p on standard CPU, bounded to production tick cadence.

### 2.3 Automatic On-Air Animation Sync (`openmix-video/src/engine.rs`)

Add `SourceControl::UpdateTitleConfig(TitleConfig)` and `SourceControl::SetTitleOnAir(bool)`.
In `VideoEngine::sync_state`, compute `is_on_air` for each Title input: `true` if the input is currently assigned to any active Overlay (`OverlayState::TransitioningIn | OnAir`) OR is `program` / active transition target on `MixId::Main`.
When `is_on_air` transitions `false -> true` (and `title_config.animation.auto_animate_on_air == true`), send `SourceControl::SetTitleOnAir(true)` to trigger `Intro`; when transitioning `true -> false`, send `SourceControl::SetTitleOnAir(false)` to trigger `Outro`. Explicit manual triggers (`TriggerTitleAnimation` via `trigger_seq`) always take precedence immediately.

---

## 3. Live Data Sources Runtime (`openmix-video/src/data.rs` + `openmix-app`)

### 3.1 Pure-Rust Parsers & Selector Engine (`openmix-video/src/data.rs`)

1. **JSON Path Selector (`extract_json_value`):**
   - Accepts optional leading `$.` or `$`, dot-separated keys, and `[index]` array indexing (e.g., `home.score`, `$.teams[0].name`, `0.headline`).
   - When the root JSON value is an Array of Objects/Values, `selected_row` selects `root[selected_row]` as the active row context (so a selector like `name` resolves `root[selected_row].name`), while an explicit `$[i].key` still addresses the whole root!
   - Formats JSON primitives cleanly (`String` unquoted, integers/floats without extra quotes, booleans as `"true"`/`"false"`, null as empty string).
2. **RFC-4180 CSV/TSV Parser (`parse_csv`):**
   - Pure Rust, zero new external crates; supports quoted fields, escaped `""`, CRLF/LF newlines, custom single-char delimiter (`,`, `;`, `\t`, `|`), and `has_header: bool`.
   - When `has_header == true`, column selectors resolve by header name (case-sensitive first, then case-insensitive fallback) OR 0-based numeric column index (`0`, `1`, ...).
   - Reports exact `row_count` (excluding header row) and builds `preview_fields` for `selected_row`.
3. **Format Template & Color Conversion:**
   - If `binding.format_template` is non-empty, replaces `{value}` with the resolved string; if missing/empty, uses `binding.fallback`.
   - For `DataBindingTargetKind::Color`, parses `#RRGGBB` or `#RRGGBBAA` (case-insensitive) into `[u8; 4]`.

### 3.2 Async Runtime Workers (`DataSourceManager`)

Owned by `StudioRuntime` in `openmix-app` (cancelled cleanly via `CancellationToken` on shutdown):
- Watches `StudioSnapshot` updates for `data_sources` and `data_bindings`.
- Spawns/updates/stops one lightweight async task per enabled `DataSourceId`:
  - `JsonFile` / `CsvFile`: polls file `modified` metadata + size every `poll_interval_ms` (plus immediate reload on `refresh_seq` or `selected_row` change); caps file read at `4 MiB`.
  - `HttpJson`: uses `reqwest::Client` (`timeout = 5s`, max redirects = 3, body capped at `2 MiB`) polling every `poll_interval_ms` (and immediately on `refresh_seq`).
  - `WebSocketJson`: connects via `tokio-tungstenite` with exponential backoff (`500 ms` -> `10 s`), re-evaluating bindings on every incoming text frame.
- Whenever a source updates or `selected_row` / `data_bindings` changes:
  1. Dispatches `CoreCommand::ReportDataSourceStatus` (only when health/row_count/preview actually changed or on new payload).
  2. Evaluates every `DataFieldBinding` referencing that `source_id`, deduplicates against the target input's current `InputDynamicFields`, and dispatches `CoreCommand::ApplyDynamicFieldBatch` only for fields whose resolved value changed.

---

## 4. API, Shortcuts & Web Controller (`openmix-api`)

### 4.1 Legacy / Shortcut Functions (`crates/openmix-api/src/functions/`)

Complete previously stubbed Title functions and add Live Data / Animation functions:
- `SetTextVisible`, `SetTextVisibleOn`, `SetTextVisibleOff`, `SetImageVisible`, `SetImageVisibleOn`, `SetImageVisibleOff` → `CoreCommand::SetInputFieldVisibility`.
- `PauseRender` → `CoreCommand::SetTitleRenderPaused { id, paused: true }`.
- `ResumeRender` → `CoreCommand::SetTitleRenderPaused { id, paused: false }`.
- `TitlePlayIntro` → `CoreCommand::TriggerTitleAnimation { id, phase: TitlePlaybackPhase::Intro }`.
- `TitlePlayOutro` → `CoreCommand::TriggerTitleAnimation { id, phase: TitlePlaybackPhase::Outro }`.
- `DataSourceNextRow` → `CoreCommand::StepDataSourceRow { id, delta: 1 }` (resolves `Value` by `DataSourceId` UUID or exact/case-insensitive source name).
- `DataSourcePreviousRow` → `CoreCommand::StepDataSourceRow { id, delta: -1 }`.
- `DataSourceSelectRow` → `CoreCommand::SetDataSourceRow { id, row }` (`Value = "<source>,<row>"`).
- `DataSourceRefresh` → `CoreCommand::RequestDataSourceRefresh { id }`.

### 4.2 JSON v1 HTTP Endpoints (`crates/openmix-api/src/http/`)

All endpoints follow existing `authorize` middleware and `RequestPolicy`:
- `GET /api/v1/titles/templates` — returns the built-in template catalog (`id`, `name`, `description`, `text_fields`, `color_fields`, `has_ticker`).
- `POST /api/v1/titles/{input}/animation` — body `{"action": "intro" | "outro" | "hold" | "hide" | "pause" | "resume"}`.
- `GET /api/v1/data-sources` — returns `{ "sources": [...redacted...], "bindings": [...] }`.
- `POST /api/v1/data-sources` — creates/upserts a data source.
- `DELETE /api/v1/data-sources/{id}` — removes a data source and its bindings.
- `POST /api/v1/data-sources/{id}/row` — body `{"row": N}` or `{"delta": 1 | -1}`.
- `POST /api/v1/data-sources/{id}/refresh` — triggers immediate refresh.
- `POST /api/v1/data-bindings` — upserts a `DataFieldBinding`.
- `DELETE /api/v1/data-bindings` — removes a binding (`input_id`, `field_name`, `target_kind`).

### 4.3 Web Controller Integration (`controller.html`)

Add a clean **`Titles / Títulos`** tab/section to the mobile/tablet Web Controller (zero external assets, strict SHA-256 CSP preserved, PT-BR/EN localized):
- Lists all `InputKind::Title` inputs with editable text fields (`SetText` on Enter/Apply), `Intro` / `Outro` trigger pills, and Overlay `1..4` quick toggle.
- Lists active Data Sources with live health badge and one-tap `Prev` / `Row N/M` / `Next` + `Refresh` buttons for live sports/news operation from a phone or tablet.

---

## 5. Built-in Title Editor & Data Sources UI (`openmix-ui`)

1. **Add Input -> Title Dialog (`dialogs/add.rs`):**
   - Selector for all 6 built-in templates (`Lower Third Clean`, `Lower Third Accent`, `Scoreboard`, `Breaking Ticker`, `Corner Bug`, `Full Slate`) plus custom `.svg` file browse.
   - Dynamically displays the template's initial text/color fields and Intro animation preset selector.
2. **Input Card Quick Button (`inputs.rs`):**
   - Title inputs show a crisp `Title` button on the card control row (matching `Call` on Call inputs) and a context-menu entry `Edit Title...` opening `ActiveModal::TitleEditor { input_id }`.
3. **Title Editor Modal (`dialogs/title.rs` — `ActiveModal::TitleEditor { input_id }`):**
   - **Live Preview Pane:** Renders the input's live GPU texture (`SurfaceTarget::Input(input_id)`) with a toggleable **Broadcast Safe Margins** overlay (90% Action Safe dashed amber rect + 80% Title Safe dashed cyan rect) and transport pills (`Play Intro`, `Play Outro`, `Hold`, `Pause/Resume`).
   - **Fields & Data Tab:** Lists every field discovered by `inspect_title_template` (plus any custom fields in `dynamic_fields`), with live text editors, visibility toggle (`Visible`), RGBA color pickers, image file pickers, and an inline **Data Binding** row per field (`Unbound` or `<Source> :: <selector>` + optional format template).
   - **Typography & Motion Tab:** Font family input/preset dropdown (`Default`, `Sans-Serif`, `Serif`, `Monospace`, `Segoe UI`, `Arial`, `DejaVu Sans`), Font Scale slider (`0.50x..=2.00x`), X/Y Safe Offset sliders (`-0.50..=0.50`), Intro & Outro animation pickers, Easing picker, Intro/Outro duration sliders (`0..=2000 ms`), Auto-Animate On-Air checkbox, and Ticker Speed slider (when applicable).
4. **Live Data Sources Modal (`dialogs/data.rs` — `ActiveModal::DataSources`):**
   - Accessible from the Top Bar (`Data`) and from inside the Title Editor (`Manage Data Sources...`).
   - Create/edit/delete `JSON File`, `CSV File`, `HTTP JSON`, and `WebSocket JSON` sources (with file picker for JSON/CSV, poll interval, delimiter/header options for CSV, URL + masked headers for HTTP).
   - Live status badge (`ACTIVE` / `IDLE` / `ERROR`), row stepper (`Prev` / `Row N of M` / `Next`) + `Refresh Now` button, and a live key/value inspector table showing the parsed fields of the current payload/row.

---

## 6. Acceptance Criteria & Verification Gates

1. **Unit & Integration Tests (`openmix-core`):** Preset round-trip preserving v0.1–v0.3 backward compatibility; `TitleConfig` validation; `SetInputFieldVisibility`, `TriggerTitleAnimation`, `SetTitleRenderPaused`, and full `DataSource`/`DataBinding` CRUD + cascade delete on `RemoveInput`.
2. **Animated Rendering & Benchmark Tests (`openmix-video`):** All 6 built-in templates render non-empty premultiplied RGBA frames; `Intro` -> `Hold` -> `Outro` -> `Hidden` phase transitions produce distinct intermediate frames; `Hold` static title achieves zero redundant re-rasterizations; scrolling ticker shifts pixels across ticks; `PauseRender` freezes animation; custom SVG path traversal is rejected; 60 fps sustained rasterization test passes.
3. **Live Data E2E Tests (`openmix-video`, `openmix-api`, `openmix-app`):** Real local JSON file update, CSV file with row stepping, local mock HTTP JSON server, and local mock WebSocket server automatically update Title input fields end-to-end; API endpoints redact sensitive headers; Web Controller serves with valid SHA-256 CSP and Title/Data controls.
4. **UI Tests (`openmix-ui`):** Headless `egui` tests exercise Add Title (all templates), opening `TitleEditor`, toggling Safe Margins, editing fields, configuring animation/typography, and managing `DataSources` + row stepping without panics.
5. **Repo Gates:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, feature-gate checks (`wasapi-backend`, `cpal-backend`, `desktop`), and `cargo test --workspace` pass 100% on Windows and Ubuntu CI.
