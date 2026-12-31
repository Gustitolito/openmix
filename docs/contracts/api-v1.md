# OpenMix API v1

The contract version is `1.0` and the major version is `1`. The running build reports its own application version independently. HTTP JSON, legacy XML, WebSocket and TCP tally each advertise protocol version `1.0` in the version response.

## HTTP JSON

The default HTTP listener is loopback on port 8088. When configured, send `Authorization: Bearer <token>` or `Authorization: Basic <base64(username:password)>`. Health supports unauthenticated access when `allow_unauthenticated_health` is enabled. The controller shell and its auth-info endpoint are public. Requests are subject to the configured Host and Origin policy.

Every response under `/api/v1/` carries `X-OpenMix-Api-Version: 1`, including upgrade, conditional and error responses. CORS exposes `ETag` and `X-OpenMix-Api-Version`. JSON request bodies use `Content-Type: application/json`.

### Discovery and studio control

All paths in the HTTP tables are relative to `/api/v1`.

| Method and path | Request and response |
| --- | --- |
| `GET /health` | `status` is `"ok"`. `version` is the application version. Also returns `api_version`, `preset_schema_version`, `revision`, `clock_us`, `ws_clients` and `tcp_clients`. |
| `GET /version` | Returns `app_version`, `api_version`, `api_major`, `preset_format` (`"openmix-preset"`), `preset_schema_version` (1), `plugin_abi_version` (1), `protocols` and `capabilities`. Protocol keys are `http_json`, `legacy_xml`, `websocket` and `tcp_tally`. |
| `GET /diagnostics` | Returns the telemetry fields below. |
| `GET /state`, `GET /snapshot` | Same `StudioSnapshot`. With `?meters=true`, returns `{ "snapshot": …, "meters": … }`. Both send `Cache-Control: no-store` and an `ETag` consisting of the quoted decimal revision. A matching `If-None-Match`, including a weak tag or `*`, returns 304 with the ETag and an empty body. The ETag tracks the studio revision. |
| `POST /command` | Send `{"kind":"core","command":{"SetPreview":{"mix":"Main","input":"<uuid>"}}}` or `{"kind":"function","function":"Cut","params":{"Mix":"1"}}`. Success returns `{ "ok": true, "revision": …, "events": […] }`. Named function parameters are case-insensitive. Top-level parameters override the same keys in `params`. |
| `GET /functions` | Array of named functions, each with `name`, `category` and `parameters`. Parameter descriptors include `name`, `type`, `default` and `description`. The catalog covers the HTTP, WebSocket and TCP named-function interfaces. |
| `GET /shortcuts`, `POST /shortcuts` | List or upsert a `ShortcutRule`. Upsert returns the saved rule. |
| `DELETE /shortcuts/{id}` | Delete a shortcut by UUID. Returns 204 on success or 404 with `ShortcutNotFound`. |
| `GET /controller/auth-info` | Returns `auth_required` and `scheme` for the browser controller. |
| `POST /ws-ticket` | Issue a single-use WebSocket ticket. Returns `ticket` and `expires_in_secs` (30). |
| `GET /ws` | Upgrade to WebSocket. See framing below. |

The `capabilities` array advertises contract support for `switcher`, `overlays`, `extended_overlays`, `audio_mixer`, `recording`, `iso_recording`, `streaming`, `openmix_call`, `fullscreen_outputs`, `web_controller`, `animated_titles`, `live_data_sources`, `instant_replay`, `virtual_camera`, `web_browser`, `ptz`, `media_plugins`, `app_audio`, `multiview_24`, `iso_audio_buses`, `dual_canvas`, `omt_transport` (built-in Open Media Transport inputs and outputs), `reference_plugins` (the C ABI v1 reference adapters and the `/outputs/external` control), `live_captions` (open GPU caption overlay and local STT / live-text), `closed_captions_cea608` (ATSC A/53 `GA94` CEA-608/708 SEI injection and `.vtt`/`.srt` sidecars), `voice_auto_switch` (voice-activity camera director), `broadcast_audio_dsp` (5-band parametric EQ, De-Esser, full dynamics, presets and loudness targets), `audio_auto_ducking` (real-time sidechain auto-ducking), `macros` (multi-step declarative macro engine), `native_osc` (pure-Rust OSC 1.0 UDP backend) and `native_midi` (cross-platform OS MIDI backend). Runtime availability of platform backends is reported by their corresponding endpoints.

Diagnostics returns string fields `app_version` and `api_version`. Its integer fields are `uptime_ms` (monotonic elapsed milliseconds since server startup), `revision`, `clock_us` (studio clock), `input_count`, `ws_clients`, `tcp_clients` and `streaming_active_channels` (connecting, live or reconnecting). `active_program_input` is the Main Program input UUID or null. `recording_active`, `iso_active`, `virtual_camera_active`, `replay_recording` and `replay_playing` are booleans. Replay playback is active when either channel is playing.

Since application version 1.1, diagnostics also returns a cached `preflight` object. Its `revision` is the assessed studio revision or null. Its `freshness` is one of `unchecked`, `pending`, `fresh`, `stale` or `timed_out`. Only a fresh assessment supplies checks. Each check contains `code`, `severity` (`pass`, `warning`, `error` or `unknown`), `target`, optional item UUID `item_id` and structured `details`. See the [wire types](../../crates/openmix-core/src/preflight.rs) for disk thresholds, tool origin and encoder fields. A null session limit means capacity is unknown. Reading diagnostics never launches probes. Clients should tolerate missing fields on older servers and new codes on newer servers.

A valid reset, preset replacement or removal of an input feeding a protected output can return `CoreConflict` (HTTP 409 in strict mode, 500 in legacy compatibility mode). Stop or reroute the affected output first. Authorization and path checks still apply.

The core `CoreCommand`, `StudioSnapshot`, `StudioEvent` and `AudioMeterFrame` wire types and API shortcut models define the typed payloads for these routes. Input IDs are UUID strings. Where a path takes an input selector, the same input lookup rules as named functions apply.
[Core commands](../../crates/openmix-core/src/command.rs) · [Snapshot](../../crates/openmix-core/src/snapshot.rs) · [Events](../../crates/openmix-core/src/event.rs) · [Meters](../../crates/openmix-core/src/audio.rs) · [Shortcuts](../../crates/openmix-api/src/shortcuts/model.rs) · [Function catalog](../../crates/openmix-api/src/functions/catalog.rs)

### Calls, titles and data

| Method and path | Request and response |
| --- | --- |
| `GET /calls` | Lists Call inputs with `input_id`, `config` and `status`. |
| `POST /calls` | Create a Call input with `label`, `server_url` and optional `room_id`, `slot_id`, `title`, `category`, `return_video`, `return_audio`, `return_video_preset` and `relay_only`. Returns 201 with `input_id`. |
| `POST /calls/server` | Configure `server_url` and `host_api_key`. Returns 200 with an empty body. |
| `POST /calls/{input_id}/return` | Update supplied `return_video`, `return_audio`, `return_video_preset` and `relay_only` fields. Returns 200 with an empty body. |
| `POST /calls/{input_id}/rotate`, `POST /calls/{input_id}/kick` | Rotate the invite or disconnect a guest. Returns 200 with an empty body. |
| `POST /calls/{input_id}/cue` | Send `{"text":"…"}` to the guest. Returns 200 with an empty body. |
| `GET /titles/templates` | Array of built-in title template descriptors. |
| `POST /titles/{input}/animation` | Apply an `action` of `intro`, `outro`, `hold`, `hide`, `pause` or `resume`. Returns `ok` and `revision`. |
| `GET /data-sources` | Returns `sources` with redacted configuration and runtime fields, and `bindings`. |
| `POST /data-sources`, `DELETE /data-sources/{id}` | Upsert a `DataSourcePreset` (omit `id` to allocate one), or delete by UUID. Upsert returns `ok`, `revision` and `id`. Delete returns `ok` and `revision`. |
| `POST /data-sources/{id}/row`, `POST /data-sources/{id}/refresh` | Select a zero-based `row` or step using `delta` of -1 or 1, or request an immediate refresh. Returns `ok` and `revision`. |
| `POST /data-bindings`, `DELETE /data-bindings` | Upsert a `DataFieldBinding`, or delete by JSON body containing `input_id`, `field_name` and `target_kind`. Returns `ok` and `revision`. |

The preset schema defines the persisted Call, title, data source and binding wire types. [Preset schema](preset-v1.schema.json) · [Call routes](../../crates/openmix-api/src/http/calls.rs) · [Title and data routes](../../crates/openmix-api/src/http/titles.rs)

### Configuration history

The `history` object in `GET /state` contains `can_undo`, `can_redo`, `undo_depth`, `redo_depth`, `undo_action` and `redo_action`. Actions are command names or null. A session stores up to 64 configuration edits.

`POST /history/undo` and `POST /history/redo` take no body and return `ok`, `revision` and `events`. An empty stack returns a successful no-op. A restoration that would disrupt a protected live output returns 409 with `CoreConflict` and leaves history intact. The same operations are available as `UndoConfig` and `RedoConfig` named functions. Discover support through the `config_history` capability.

### Replay

Replay route bank and camera selectors are one-based. Channels use `a` or `b`. Synchronous replay mutations return `ok`, `revision` and `events`.

| Method and path | Request and response |
| --- | --- |
| `GET /replay` | Returns `ReplayState`. |
| `POST /replay/config` | Send `ReplayConfig`. Optional `camera_storage_directories` maps camera keys `"1"` through `"4"` to directory paths. Blank or omitted overrides use `storage_directory`. |
| `POST /replay/recording` | Send `{"active":true}` or `{"active":false}`. |
| `POST /replay/mark` | Select `action` of `in`, `out`, `last_seconds` or `cancel`. In and out accept optional `at_ms`. Out and last-seconds accept `name`, `bank`, `camera` and `speed`. Last-seconds accepts `seconds`. |
| `GET /replay/events` | Lists events, optionally filtered by `?bank=1` through `?bank=8`. |
| `POST /replay/events/{id}`, `DELETE /replay/events/{id}` | Update or remove a replay event by UUID. Update accepts `name`, `bank`, `mark_in_ms`, `mark_out_ms`, `default_camera` (alias `camera`), `speed` and `favorite`. |
| `POST /replay/banks/{bank}/clear` | Clear a bank. |
| `POST /replay/channel/{channel}/transport` | Send an `action` from the transport table below. |
| `POST /replay/events/{id}/export` | Export with `output_path` and optional `camera` and `speed`. Returns 202 with `{"ok":true}`. |

| Transport action | Additional properties |
| --- | --- |
| `play`, `pause`, `toggle`, `live`, `to_air`, `return_to_live` | None |
| `stop` | Optional `return_to_live` |
| `seek`, `jump_relative`, `step_frames` | `position_ms`, `delta_ms`, `delta_frames`, respectively |
| `speed`, `camera`, `loop`, `quad_view` | `speed`, `camera`, `enabled`, `enabled`, respectively |
| `play_event`, `play_last` | Optional `camera`, `speed`, `to_air`. Play-event requires `event_id`. |
| `play_bank` | `bank` and optional `to_air` |

The channel response exposes the ephemeral `quad_view` flag, which defaults to false. The `ReplaySetQuadView` named function takes a boolean `Value` and `ReplayToggleQuadView` flips the flag. Both accept an optional `Channel` of `a` or `b` and use the selected Replay channel when omitted. Discover support through the `replay_quad_view` capability.

[Replay routes and wire types](../../crates/openmix-api/src/http/replay.rs)

### PTZ, browser and outputs

| Method and path | Request and response |
| --- | --- |
| `POST /ptz/discover` | Discover cameras. Returns an array of device descriptors. |
| `GET /ptz/{input}` | Returns `config` (redacted or null) and `status`. |
| `POST /ptz/{input}/config` | Send `PtzConfig` fields plus optional `clear_password`. Returns `ok` and `revision`. |
| `POST /ptz/{input}/move`, `POST /ptz/{input}/stop`, `POST /ptz/{input}/focus`, `POST /ptz/{input}/home` | Move with `pan`, `tilt` and `zoom`. Focus takes `mode` of `auto`, `manual`, `near`, `far` or `stop`, and optional `speed`. Stop and home take no body. Returns `ok`. |
| `POST /ptz/{input}/presets/{slot}/save`, `POST /ptz/{input}/presets/{slot}/recall`, `DELETE /ptz/{input}/presets/{slot}` | Save (optional `name`), recall or remove a preset in slot 1 through 16. Actions return `ok`. Removal also returns `revision`. |
| `POST /browser/{input}/reload`, `POST /browser/{input}/navigate`, `POST /browser/{input}/css`, `POST /browser/{input}/interact` | Reload, change `url`, set `css` or inject a typed mouse/key event. Returns `ok`. Navigation and CSS updates also return `revision`. |
| `GET /outputs/dual-canvas` | Returns the current `DualCanvasConfig` including defaults. |
| `POST /outputs/dual-canvas` | Replaces the configuration. Omitted fields use defaults. |
| `POST /outputs/dual-canvas/framing/{input}` | Sets a `VerticalFraming` for an input selector. |
| `DELETE /outputs/dual-canvas/framing/{input}` | Clears the override and restores the default fit. |
| `GET /outputs/multiview` | Returns the current `MultiviewConfig`, including its layout and HUD flags. |
| `POST /outputs/multiview` | Replaces `MultiviewConfig`. Omitted fields use their defaults. Returns `ok` and `revision`. |
| `POST /outputs/iso/audio-buses` | Replaces `audio_buses` and `per_input_audio_buses`. Omitted collections default to empty. Returns `ok` and `revision`. Changing the selection during active ISO recording returns 409 with `CoreConflict`. |
| `GET /outputs/virtual-camera`, `POST /outputs/virtual-camera` | Read status or apply `VirtualCameraConfig` and return updated status. |
| `GET /outputs/virtual-camera/stream.mjpeg` | Multipart JPEG stream while the virtual camera is active. |
| `GET /outputs/external`, `POST /outputs/external` | Read or apply the external output. See below. |
| `GET /plugins`, `POST /plugins/rescan` | List installed plugins or rescan and return the plugin list. |
| `GET /audio/applications` | Array of discoverable application audio targets. |

MultiView layouts include `Grid6x4` (24 cells) and `TopPreviewProgram24` (Preview and Program above 24 input cells). Key `cell_overrides` by 1-based strings `"1"` through `"26"`. Sources use the preset schema tags, for example `"Preview"`, `{"Input":"<uuid>"}` or `{"MixProgram":"Mix2"}`. `Auto` uses the layout's routing. Overrides outside the current layout apply when a layout with those cells is selected. The named function `SetMultiviewLayout` accepts the layout name as `Value` and preserves the HUD settings and overrides. `ReplayChannel` and `ReplayQuad` select a channel using `"a"` or `"b"`. `ReplayChannel` displays the channel output supplied by its Replay input. `ReplayQuad` displays a synchronized four-angle frame independently of the channel toggle.

ISO bus lists accept up to eight distinct values from `Master` and `BusA` through `BusG` in recording order. Per-input overrides use existing input UUIDs in lowercase hyphenated form. An empty override selects zero mixer buses. Without an override, the global list applies. An empty global list uses the legacy Master reference setting. The optional pre-fader input audio stream precedes any mixer buses. Read the settings in `/state` under `outputs.iso_recorder`.

`POST /outputs/external` accepts any subset of `backend` (`virtual_camera`, `omt`, `sdi`, `ndi` or `custom`), `target_name`, `video_source` (an output routing source such as `"Program"`), `audio_bus`, `pixel_format` (`NV12`, `UYVY`, `YUY2`, `BGRA8`, `RGBA8`, `P010LE` or `YUV420P`) and `active`. Omitted fields keep their values and unknown fields return 400. Changing the backend, target or pixel format of a running external output without stopping returns 409 with `CoreConflict`. Both routes return `active`, `backend` (also `null_memory` for the test sink), `target_name`, `video_source`, `audio_bus`, `pixel_format`, `active_backend`, `frames_sent` and `last_error`. For an OMT output, `target_name` is the advertised stream name, or `omt://<bind-ip>:<port>/<name>` to choose the listen address (port 0 picks a free port; otherwise the first free port in 6400–6600 is used). `active_backend` then holds the reachable `omt://host:port/name` URL. `pixel_format` is the format requested from the plugin. Frames carry their actual format, which is the routed readback format (NV12 for even production rasters). The built-in OMT output sends that format unchanged, and RGBA or BGRA frames keep straight alpha. When no loaded plugin can open the requested backend, `last_error` explains why.

`GET /plugins` returns `loaded` (each entry has `id`, `display_name`, `version`, `vendor`, `license`, `capabilities`, `protocol` and `builtin`), `diagnostics` and discovered `sources` (`protocol`, `name` and `url`, for example `omt://192.168.1.20:6400/Camera%201`). The built-in OMT transport is listed as `openmix.omt.builtin` with protocol `Omt`. A native plugin for the same protocol is tried first. Preflight warns with `media_plugin_unavailable` (target `plugin`, `details.protocol`) when a plugin-backed input or the configured external output has no capable plugin.

[PTZ routes](../../crates/openmix-api/src/http/ptz.rs) · [Browser routes](../../crates/openmix-api/src/http/browser.rs) · [Browser events](../../crates/openmix-core/src/browser.rs) · [Output routes](../../crates/openmix-api/src/http/ecosystem.rs) · [Virtual camera and external output types](../../crates/openmix-api/src/ecosystem.rs)

### Errors

Native JSON application errors have an `error` object with string `code` and `message`, and `field` as a string when available or null. Existing readers can continue to use the equivalent top-level `code` and `message` and `ok: false`.

```json
{
  "ok": false,
  "code": "InvalidParameter",
  "message": "invalid parameter 'kind': expected core or function",
  "error": {
    "code": "InvalidParameter",
    "message": "invalid parameter 'kind': expected core or function",
    "field": "kind"
  }
}
```

| Status | Meaning |
| --- | --- |
| 400 | Malformed request or invalid parameter |
| 401 | Missing or invalid credentials |
| 403 | Forbidden host, origin or path |
| 404 | Missing entity, unknown function or route |
| 405 | Unsupported method for the route |
| 409 | Studio or backend state conflict |
| 413 | Request body exceeds the configured limit |
| 415 | Unsupported request content type |
| 422 | Valid request structure rejected by parameter or studio validation |
| 500 | Internal or I/O failure |
| 501 | Operation unsupported by the runtime |
| 503 | Runtime unavailable, overloaded or shutting down |

HTTP routing, transport policy, media-type and upgrade rejections may carry an empty or plain-text body. Use the HTTP status for those responses. Error messages are for display. Branch on `code` for application errors. [Error mapping](../../crates/openmix-api/src/error.rs)

## Legacy XML and named functions

`GET /api` (also `/api/`) without `Function` returns a UTF-8 XML snapshot with `Cache-Control: no-store`. The default root is `<openmix>`. A configured compatibility alias changes the root tag.

| Elements | Contents |
| --- | --- |
| `version`, `application`, optional `preset` | Application build version, `OpenMix` and loaded preset name |
| `inputs/input` | Inputs in slot order with `key` (UUID), `number` (slot), title, type, playback and audio attributes, and child elements for layers and dynamic fields |
| `overlays/overlay` | Eight channels numbered 1 through 8. Empty when off. Active channels contain an input slot. Preview channels carry `preview="True"`. |
| `preview`, `active`, `mix`, `fadeToBlack` | Main Preview and Program slots at the root. Mixes 2 through 4 each have a numbered `mix` with the same two children. A missing assignment is slot 0. |
| `transitions/transition` | Four slots with `number`, `effect` and `duration` in milliseconds |
| `recording`, `streaming` | Recording has `duration` in whole seconds and `filename1`. Streaming has `channel1` through `channel3` flags. Element text is the corresponding activity flag. |
| `external`, `fullscreen`, `playList`, `multiCorder` | External output, fullscreen 1, playlist and ISO recorder flags |
| `replay` | Attributes `recording` (lowercase boolean), `channel`, `bank` (one-based), `events` and `bufferMs` |
| `audio`, `dynamic` | Master and bus audio controls and meters. Dynamic input UUIDs and values are exposed as `input1` through `input4` and `value1` through `value4`. |

Legacy flag fields use `True` and `False` unless specified otherwise. XML text and attributes are escaped. [XML renderer](../../crates/openmix-api/src/xml/snapshot.rs)

Each `input` has `key`, `number`, `type`, `title`, `shortTitle`, `state`, `position`, `duration`, `loop`, `muted`, `volume`, `balance`, `solo`, `audiobusses`, `meterF1`, `meterF2` and `gainDb` attributes. `markIn`, `markOut` and `selectedIndex` appear when set. Playback time attributes are in milliseconds. Input text contains the title. Input layers use child `overlay` elements with a zero-based `index`, a source UUID `key` and a `position` child with `panX`, `panY`, `zoomX`, `zoomY`, `cropX1`, `cropY1`, `cropX2` and `cropY2`. Dynamic fields use `text`, `image` and `color` children with zero-based `index`, `name` and the field value as text. Colors use `#RRGGBBAA`.

The `audio` element has `master` and `busA` through `busG` children with `volume`, `muted`, `meterF1` and `meterF2` attributes. Master adds `headphonesVolume`. Buses add `sendToMaster` and `name`.

Overlay functions accept channels 1 through 8 via `OverlayInputN`, its `In`, `Out`, `Off`, `Zoom` and `Last` suffixes, and `PreviewOverlayInputN`. Named transitions `Stinger1` through `Stinger8` use the corresponding configured media slots.

Invoke functions with `GET /api?Function=Cut&Input=2` or `POST /api` using a URL-encoded form or a JSON object. Keys are case-insensitive, with query parameters overriding body fields. A plain-text success is `Function completed successfully.`. Request JSON with `format=json` or `Accept: application/json` to receive `ok`, `function` and `revision`. Legacy function errors default to status 500 and text. With strict HTTP status enabled, errors use semantic statuses and a JSON request for the response returns the legacy flat `ok`, `code`, `message` error body.

## WebSocket

Connect to `/api/v1/ws` using standard HTTP authentication or a one-use ticket passed in `Sec-WebSocket-Protocol: openmix-v1, openmix-ticket.<ticket>`. The server selects `openmix-v1` when offered. Application messages are JSON text frames.

The initial frame has `type: "snapshot"` and carries both the hello and the baseline state. The `hello` member contains `type: "hello"`, `api_version` and `api_major`. The frame also carries the application `version`, `revision`, `snapshot` and `meters`. A snapshot sent after event lag supplies a new baseline.

| Server frame `type` | Payload |
| --- | --- |
| `snapshot` | `version`, `revision`, `snapshot`, `meters` and the initial `hello` member |
| `event` | `revision`, `timestamp_us` and `event`. Replay events can also carry `replay` and `replay_revision`. |
| `tally` | `revision`, `tally_string`, nullable `program` and `preview` input UUIDs |
| `meters` | `meters`, emitted at the subscribed cadence when readings change |
| `ack` | `id`, `ok: true`, `revision` |
| `error` | `id`, `code`, `message`. Missing request IDs are null. |
| `pong` | Echoes the `ts` value from an application ping |

Client frames use `type: "function"` with the HTTP named-function parameters, `type: "command"` with a `command` object, `type: "subscribe"` with a `streams` array of `events`, `tally` and/or `meters`, or `type: "ping"` with optional `ts`. Supply `id` on commands to correlate replies. Streams default to enabled. Subscribe replaces the stream set and accepts `meter_interval_ms`, clamped to 16–1000 ms.
[WebSocket handler](../../crates/openmix-api/src/http/websocket.rs)

## TCP tally and activators

The default TCP listener is loopback port 8099. Client commands use UTF-8 with LF or CRLF and a maximum line length of 65,536 bytes. Server lines end in CRLF. Command verbs and subscription topics are case-insensitive. On connection the server sends `VERSION OK OpenMix 0.1.0\r\n`, the compatibility banner.

| Client command | Server response or behavior |
| --- | --- |
| `AUTH <credential>` | `AUTH OK` on success. Use the raw bearer token or `username:password` when Basic auth is configured. Three failed attempts close the connection. |
| `VERSION` | `VERSION OK OpenMix 0.1.0` |
| `TALLY` | `TALLY OK <digits>`. Each character corresponds to one input in slot order. `0` is off-air, `1` is Program and `2` is Preview. Program takes precedence. |
| `XML` | `XML <byte-length>\r\n` followed by exactly that many UTF-8 bytes. Read the payload by length. |
| `XMLTEXT <xpath>` | `XMLTEXT OK <text>` from the supported XPath subset. |
| `FUNCTION <name> [key=value&…]` | `FUNCTION OK Completed` on success. Parameters use URL form encoding. |
| `SUBSCRIBE TALLY` | `SUBSCRIBE OK TALLY`, an immediate `TALLY OK <digits>`, then updates on tally change. |
| `SUBSCRIBE ACTS` | `SUBSCRIBE OK ACTS`, then asynchronous activator updates. |
| `UNSUBSCRIBE TALLY`, `UNSUBSCRIBE ACTS` | Stops the corresponding stream and returns `UNSUBSCRIBE OK <topic>`. |
| `ACTS <name> [input_slot]` | Read an activator as `ACTS OK <name> [input_slot] <value>`. |
| `QUIT` | `QUIT OK` and connection close. |

Activator updates use `ACTS OK <name> [input_slot] <value>` framing. Errors use `<verb> ER <reason>` or `ER <reason>` when a command cannot be identified. With auth enabled, only `AUTH` and `QUIT` are accepted before authentication. [TCP protocol](../../crates/openmix-api/src/tcp/protocol.rs) · [TCP session](../../crates/openmix-api/src/tcp/mod.rs)

Per-input activators take a one-based slot. They include `Input` and `InputPreview` (with `Mix2` through `Mix4` suffixes for auxiliary mixes), `InputDynamic1` through `InputDynamic4`, `InputPlaying`, `InputAudio`, `InputAudioAuto`, `InputSolo`, `InputVolume`, `InputMasterAudio`, `InputBusAAudio` through `InputBusGAudio` and `Overlay1` through `Overlay8`. Global activators include `Overlay1Any` through `Overlay8Any`, `FadeToBlack`, `Recording`, `Streaming`, `External`, `MultiCorder`, `Fullscreen`, `MasterHeadphones`, and master and bus audio, volume and bus solo signals. Flags use `0` and `1`. Volume activators use a normalized decimal with four fractional digits. [Activator mapping](../../crates/openmix-api/src/tcp/activators.rs)

## Compatibility and evolution

Within v1.x, existing routes, accepted payloads, field types, enum tags, status semantics, function names and framing stay compatible. Minor releases may add endpoints, capabilities, optional fields and opt-in messages. Clients should ignore unknown response fields, capabilities and optional message types. Bug fixes may restore documented behavior. Deprecations are announced in release notes with a replacement and migration guidance. Removal or another incompatible wire change requires a new major contract.

Presets written by v0.1.0 through v0.6.1 already used metadata format `openmix-preset` and schema version `1`. Additions to schema v1 must have defaults and use a TOML-safe representation, such as keyed maps for sparse slots. A breaking structural change requires a new preset schema version and a registered deterministic migration from the preceding version. Loaders reject version 0 and versions above the supported maximum. [Preset schema](preset-v1.schema.json)

## Dual canvas

The `dual_canvas` capability adds `VerticalProgram` to video routes and multiview cells. The default canvas is disabled, follows Main Program and uses 1080×1920 with Cover framing. Width and height must be even and within 64–4320 and 64–7680 respectively. The low eight bits of `overlay_mask` opt channels 1–8 in individually. Guides appear only on monitors. See the [preset schema](preset-v1.schema.json) for the configuration and framing fields.

Canvas mutations return `ok`, `revision` and `events`. Disabling or resizing a live routed canvas returns HTTP 409 `CoreConflict`. Framing and guide changes remain available while live.

| Function | Parameters |
| --- | --- |
| `SetDualCanvasEnabled` | Boolean `Value` |
| `ToggleDualCanvas` | None |
| `SetDualCanvasProgram` | `Input` selector or empty to clear the independent selection. Set `follow_main_program` to false to use it. |
| `SetDualCanvasSafeArea` | `Value` of `None`, `Reels`, `TikTok`, `Shorts` or `Broadcast9x16` |

## Live captions

Version 1 advertises `live_captions` and `closed_captions_cea608`. Authenticated
`GET /api/v1/captions` returns `config` and ephemeral `runtime`. Endpoint userinfo,
query and fragment are omitted from public snapshots. Keep the original URL for edits.

| POST route | JSON body |
| --- | --- |
| `/api/v1/captions/config` | Replacement CaptionConfig from preset v1. Missing fields use defaults. |
| `/api/v1/captions/text` | Required string `text`, optional string `speaker` and boolean `is_final` (defaults to true) |
| `/api/v1/captions/clear` | Empty |

Commands return `ok`, `revision` and `events`. Named functions are
`SetCaptionsEnabled` (boolean Value), `ToggleCaptions`, `PushCaptionText`
(final Value, optional SelectedName speaker) and `ClearCaptions`.

## Voice auto-switching

The `voice_auto_switch` capability adds a voice-activity camera director. Speaker rules pair a camera input with a microphone input. The director cuts (or transitions) the configured mix to the dominant speaker, to a wide shot during cross-talk and to a fallback camera during extended silence. A manual operator switch on the configured mix pauses, disarms or holds the director immediately. Auto-switches never mark the preset dirty and never enter configuration history. See the [preset schema](preset-v1.schema.json) for `auto_switch`.

| Method and path | Request and response |
| --- | --- |
| `GET /auto-switch` | Returns `config` and `runtime`. The runtime reports `status`, `active_camera`, `candidate_camera`, `candidate_hold_ms`, `current_shot_elapsed_ms`, `multi_speaker_elapsed_ms`, `silence_elapsed_ms`, `override_remaining_ms`, `last_switch_reason`, `switches_performed` and per-speaker `speaker_levels`. Live levels do not advance the snapshot `revision`. |
| `POST /auto-switch` | Replaces the whole configuration. Omitted fields use defaults. Returns `ok`, `revision` and `events`. Out-of-range values or unknown inputs are rejected without changes. |
| `POST /auto-switch/enabled` | Body `{"enabled": true}`. Arms or disarms the director. |
| `POST /auto-switch/resume` | No body. Releases a manual-override hold immediately. |

`status` is one of `Disabled`, `Armed`, `Active`, `ManualOverrideHold`, `PausedByFtb` and `PausedByTransition`. `GET /state` carries `auto_switch` with `config`, `status`, `last_switch_reason` and `switches_performed`. Events: `AutoSwitchUpdated` on status or configuration changes and `AutoSwitchSwitched` with `mix`, `target_input` and `reason` (`SingleSpeaker`, `MultiSpeakerWide`, `SilenceFallback` or `MaxShotVariety`).

| Function | Parameters |
| --- | --- |
| `SetAutoSwitchEnabled` | Boolean `Value` |
| `ToggleAutoSwitch` | None |
| `ResumeAutoSwitch` | None |

Crash recovery always restores the director disarmed.

### Broadcast audio DSP and automatic ducking

Use JSON under `/api/v1/audio`. Configuration writes return `ok`, `revision` and `events` and support Undo/Redo. Field names and numeric bounds follow the [v1 preset schema](preset-v1.schema.json).

| Method and path | Contract |
| --- | --- |
| GET / POST `/dsp/input/{input}` | Read `{input_id, dsp}` by input reference. POST the DSP object itself to replace it. |
| GET / POST `/dsp/bus/{bus}` | Read `{bus, dsp}` using master, M or A through G. POST the DSP object itself. |
| POST `/dsp/preset` | Send `{"target":{"Bus":"Master"},"preset":"MasterEbuR128"}` or use `{"Input":"<uuid>"}` for the target. Buses use Master or BusA through BusG. |
| GET / POST `/ducking` | Read or replace `{enabled,rules}`. Up to 16 rules with unique UUIDs may connect distinct input or bus endpoints. Removing an input removes its rules. |
| POST `/ducking/enabled` | Send `{"enabled":true}` to arm all enabled rules. |
| GET / POST `/loudness-target` | GET returns `{target,current}`. POST the target alone. Standards lock target LUFS, peak ceiling in dBTP and tolerance in LU. Use Custom to edit all three. |
| POST `/loudness/reset` | Reset the live measurement session. Returns `{"ok":true}` when queued or HTTP 501 if unavailable. |

Named functions include `ApplyAudioDspPreset` with exactly one of `Input` or `Bus` and a `Value` of Flat, BroadcastVoice, PodcastVocal, MusicBed, MasterEbuR128 or MasterStreaming14. Use `SetDuckingEnabled` with a boolean `Value`, `ToggleDucking` or `ResetLoudness` for live control.

When `pro` is omitted, the three legacy gains control bands 1, 3 and 5. With `pro` present, the five bands are authoritative. Default state may omit ducking (off, no rules) and loudness target (Streaming14, -14 LUFS, -1 dBTP, 1.5 LU tolerance). Other standards are EbuR128 (-23, -1, 1), AtscA85 (-24, -2, 2) and Podcast16 (-16, -1, 1.5). Targets guide metering without changing gain. In `/api/v1/state?meters=true`, each stereo reading adds non-positive `gain_reduction_db` (De-Esser, compressor and limiter combined) and `duck_reduction_db` (strongest sidechain attenuation).

### Macros, triggers, activators and MIDI/OSC

| Method and path | Request and response |
| --- | --- |
| `GET /macros`, `POST /macros` | List saved macros with live `runtime` status, or upsert a `MacroDefinition` (UUID optional). |
| `DELETE /macros/{id}` | Remove a macro by UUID. Returns 204 or 404 (`MacroNotFound`). |
| `POST /macros/{id}/run`, `POST /macros/{id}/stop`, `POST /macros/stop-all` | Execute or cancel macro runs asynchronously without blocking the mutation lock. |
| `GET /activators`, `POST /activators`, `DELETE /activators/{id}` | List, upsert, or remove persisted outbound MIDI/OSC tally activators. |
| `GET /automation/midi-osc`, `POST /automation/midi-osc` | Read or update `MidiOscSettings`, live `midi_devices`, `osc_bound_addr`, `last_midi`, and `last_osc`. |
| `POST /automation/midi/rescan` | Rescan OS MIDI input/output devices and return `MidiDeviceInventory`. |

Named functions: `RunMacro` (`Value`: macro UUID or name), `StopMacro` (`Value`: macro UUID), and `StopAllMacros`. Shortcuts created via `GET/POST/DELETE /shortcuts` persist in `StudioSnapshot.automation.shortcuts` and synchronize immediately before returning.
Crash recovery always disables OSC and MIDI, resets `osc_listen_host` to `127.0.0.1`, drops non-loopback `OscOut` activators, disables rules/steps whose sensitive `InputTarget::Title` would otherwise redirect to Preview, and scrubs sensitive user-authored strings.

`GET /api/v1/automation/midi-osc` and `POST /api/v1/automation/midi-osc` include a `backend_status` object:

- `desired_revision`: latest committed automation revision requested for transport application.
- `applied_revision`: last revision whose OSC and MIDI settings both applied successfully (`null` when not yet applied).
- `osc_error` (optional): last OSC listener bind/reconfigure failure message. A `POST` can return HTTP `200` once core settings commit even if OS port binding fails; clients must inspect `backend_status.osc_error` to detect bind failures and retry.
- `midi_error` (optional): last native MIDI open/reconfigure failure message. Failed settings are never cached as applied.

Default `MidiOscSettings` fields (`osc_enabled: false`, `osc_listen_host: "127.0.0.1"`, `osc_listen_port: 9000`, `allow_remote_osc: false`, `midi_enabled: false`) may be omitted when serialized inside `settings`; clients must apply documented defaults on deserialization.
