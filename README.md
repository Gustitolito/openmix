# OpenMix

**OpenMix** is a 100% open-source, clean-room live video production, switching, audio mixing, and streaming studio built from scratch in **Rust**.

> **Status:** Early Architecture & Active Construction

## Vision

OpenMix aims to bring professional live-production studio capabilities—low-latency GPU compositing, multi-bus real-time audio mixing, programmable transitions/overlays, multiview monitoring, and remote HTTP/TCP/WebSocket automation—into a fast, memory-safe, fully open-source Rust codebase licensed under **Apache-2.0**.

## Workspace Crates

| Crate | Responsibility |
| :--- | :--- |
| `openmix-core` | Production state model, inputs, preview/program bus, presets, transition timeline, event bus |
| `openmix-video` | Video decode/encode pipelines, capture abstractions, hardware acceleration, SRT/RTMP/NDI adapters |
| `openmix-audio` | Real-time lock-free audio mixer, buses (Master + A–G), metering, EQ/dynamics DSP |
| `openmix-compositor` | GPU-accelerated frame compositor (`wgpu`), transitions, overlays, chroma/luma key, multiview |
| `openmix-api` | Remote control HTTP/XML API, TCP tally/trigger protocol, WebSocket state stream, shortcuts |
| `openmix-ui` | Desktop broadcast UI (Preview/Program monitors, input rack, audio mixer, multiview) |
| `openmix-app` | Main executable wiring all subsystems together |

## Clean-Room Policy

OpenMix is developed under a strict two-room clean-room methodology. See [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md) before contributing.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
