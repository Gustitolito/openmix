# Contributing to OpenMix

Thank you for your interest in contributing to **OpenMix**! Whether you are fixing a bug, adding a broadcast feature, writing tests, or improving documentation, your help is welcome.

## Clean-Room Policy (Required Reading)

OpenMix is licensed under **Apache-2.0** and developed under a strict clean-room engineering policy. Before contributing code, please read [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md).

In short:
- Write all code, shaders, icons, and documentation from scratch using only the functional specifications in `docs/specs/` and open-source crates/documentation.
- **Never** submit proprietary code, decompiled source, proprietary assets, or licensing/DRM mechanisms.
- Keep `#![forbid(unsafe_code)]` intact across crates (the only scoped exceptions are documented OS audio/FFI boundaries in `openmix-audio`).

## Development Prerequisites

- **Rust** stable toolchain (`rustup`, Edition 2024) with `rustfmt` and `clippy`.
- **`ffmpeg` and `ffprobe`** on `PATH` (for media ingest, recording, ISO, and streaming integration tests).
- **GPU adapter** supporting `wgpu` (Direct3D 12 on Windows, Vulkan/Lavapipe on Linux, Metal on macOS).
- **Linux system packages (Ubuntu/Debian):**
  ```sh
  sudo apt-get update && sudo apt-get install -y \
    libasound2-dev pkg-config mesa-vulkan-drivers libvulkan1 ffmpeg \
    libxkbcommon-dev libwayland-dev libx11-dev libdbus-1-dev
  ```

## Workspace Architecture

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and the specifications in `docs/specs/`:

| Crate | Scope |
| --- | --- |
| `openmix-core` | Authoritative studio state, switching, overlays, transitions, tally, presets |
| `openmix-api` | HTTP/XML, JSON v1, TCP tally (`:8099`), WebSocket, shortcuts, triggers, MIDI/OSC |
| `openmix-audio` | Lock-free real-time audio engine, Master + Buses A–G, DSP, LUFS, WASAPI/CPAL |
| `openmix-compositor` | `wgpu` GPU rendering, WGSL shaders, keying, grading, multiview, NV12 readback |
| `openmix-video` | Rational `MasterClock`, CFR pacing, FFmpeg ingest/encode, recording, ISO, RTMP/SRT |
| `openmix-ui` | `egui`/`eframe` desktop studio interface |
| `openmix-app` | `openmix` binary combining desktop and `--headless` runtime |

## Verification Checklist Before Opening a PR

Run the same checks enforced by GitHub Actions CI:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Windows, also verify the WASAPI backend feature:
```sh
cargo clippy -p openmix-audio --all-targets --features wasapi-backend -- -D warnings
```

On Windows and Linux, verify the CPAL and desktop UI features:
```sh
cargo clippy -p openmix-audio --all-targets --features cpal-backend -- -D warnings
cargo clippy -p openmix-ui --all-targets --features desktop -- -D warnings
```

## Real-Time & Threading Guidelines

- **Audio callback (`openmix-audio`):** Zero heap allocations, zero blocking mutexes, zero syscalls on the real-time audio thread.
- **Compositor hot path (`openmix-compositor`):** Avoid per-frame GPU buffer/texture allocations; reuse pooled resources and verify with `zero_alloc_tick`.
- **Video coordinator (`openmix-video`):** Keep `openmix-vid-coord` non-blocking (no unbounded disk/network syscalls on the master tick loop) and preserve CFR lockstep between video and audio tracks.

## Finding Something to Work On

- Browse [ROADMAP.md](ROADMAP.md) to see the current milestones.
- Check [GitHub Issues](https://github.com/Gustitolito/openmix/issues) — issues tagged `good first issue` or `help wanted` are great starting points.
- For large features or architecture changes, open an issue first to align on the design before submitting a large PR.
