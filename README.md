# OpenMix

OpenMix is a live broadcast studio written in Rust. It combines GPU video switching, transitions and overlays, a multibus audio mixer, recording and streaming, and remote control. The same studio runtime runs behind the desktop interface and in headless mode.

OpenMix is licensed under Apache-2.0 and developed using a two-room clean-room process. The implementation uses the functional specifications in this repository and open-source dependencies. See the [clean-room engineering policy](docs/CLEAN_ROOM_POLICY.md).

## Workspace

| Crate | Responsibility |
| --- | --- |
| `openmix-core` | Authoritative studio state, switching, tally, events, and presets |
| `openmix-api` | HTTP/XML, JSON, TCP tally, WebSocket control, and shortcut execution |
| `openmix-audio` | Real-time audio graph, Master and A–G buses, DSP, and metering |
| `openmix-compositor` | wgpu compositing, transitions, overlays, multiview, and GPU texture sharing |
| `openmix-video` | Media ingest, video timing, recording, ISO capture, and streaming |
| `openmix-ui` | Desktop Preview and Program monitors, input rack, mixer, and controls |
| `openmix-app` | The `openmix` binary and shared desktop/headless production runtime |

## Releases

Prebuilt binaries for Windows (`x86_64-pc-windows-msvc`) and Linux (`x86_64-unknown-linux-gnu`) with `SHA256SUMS.txt` are published on the [GitHub Releases](https://github.com/Gustitolito/openmix/releases) page. See [CHANGELOG.md](CHANGELOG.md) for release notes and verified 1080p60 benchmarks.

## Quick start

Both modes require a working wgpu adapter. Put `ffmpeg` and `ffprobe` on `PATH` to use FFmpeg-backed ingest and outputs.

```sh
cargo run --release
cargo run -- --headless
```

The studio starts with SMPTE color bars on Program and an animated test pattern with stereo clapper audio on Preview. Press Ctrl+C to stop headless mode. Windows uses WASAPI when available. Use `--audio-null` to keep the mixer and meters active without device playback.

| Option | Purpose |
| --- | --- |
| `--headless` | Run the studio without a window |
| `--http-bind <ADDR>` | HTTP and WebSocket listener, default `127.0.0.1:8088` |
| `--tcp-bind <ADDR>` | TCP listener, default `127.0.0.1:8099` |
| `--no-api` | Disable the HTTP, WebSocket, and TCP listeners |
| `--preset <PATH>` | Start from a saved JSON or TOML studio preset |
| `--preset-dir <PATH>` | Set the preset directory for API file operations |
| `--audio-null` | Use the wall-clock null audio driver |
| `--no-default-inputs` | Start with an empty rack when no preset is supplied |
| `--log-level <FILTER>` | Set the tracing filter, overriding `RUST_LOG` |

## Remote control

```sh
curl "http://127.0.0.1:8088/api/"
curl "http://127.0.0.1:8088/api/?Function=Cut"
curl "http://127.0.0.1:8088/api/?Function=OverlayInput1In&Input=1"
curl "http://127.0.0.1:8088/api/v1/state"
```

Connect to TCP port 8099 and send `SUBSCRIBE TALLY` followed by CRLF. The server sends the current tally and publishes changes after switches and overlays. Use `TALLY` for a one-time query.

Connect a WebSocket client to `ws://127.0.0.1:8088/api/v1/ws`. The server sends the initial snapshot on connection. Send the following message to cut, then read the acknowledgement and resulting events.

```json
{"type":"function","id":"cut-1","function":"Cut"}
```

See the [control protocol specification](docs/specs/02-api-control-shortcuts.md).

## CI verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The app integration tests boot the headless production runtime and exercise GPU readback, audio metering, presets, shortcuts, HTTP/XML, TCP tally, and WebSocket shutdown.
