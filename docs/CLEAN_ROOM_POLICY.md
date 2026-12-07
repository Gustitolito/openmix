# OpenMix — Clean-Room Engineering Policy

OpenMix is a 100% open-source live video production & mixing studio written from scratch in Rust.

## Two-Room Firewall

To keep this repository genuinely clean-room and legally safe for open-source distribution, all engineering work is strictly separated into two walls:

### Room A — Functional Specification (Outside This Repo)
- **Allowed inputs**: Public documentation, observable application behavior, public network protocols (HTTP/TCP API, XML state schema, NDI/SRT/RTMP/FFmpeg standards), and local reference studies performed strictly outside this Git repository.
- **Allowed outputs**: Plain-language functional specifications, state machines, data schemas, protocol contracts, UI interaction flows, and acceptance criteria committed under `docs/specs/`.
- **Strict exclusions**:
  - **Never** copy source code, decompiled code, binary assets, graphics, presets, or shaders from proprietary software into this repository.
  - **Never** analyze, document, or replicate licensing, activation, DRM, or anti-tamper mechanisms. OpenMix is 100% free and open-source.

### Room B — Rust Implementation (Inside This Repo)
- **Allowed inputs**: Only `docs/specs/`, existing `crates/` source code, and open-source Rust dependencies.
- **Forbidden inputs**: Room B contributors and implementation agents must **never** read proprietary reference binaries, extracted reference directories, or raw disassembler/decompiler outputs.
- **Outputs**: Clean, idiomatic, tested Rust code under `crates/`, passing `cargo fmt`, `cargo clippy -D warnings`, and `cargo test`.
