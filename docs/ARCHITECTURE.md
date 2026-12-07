# OpenMix — Architecture Blueprint (v0.1 Draft)

## Design Principles

1. **Deterministic Broadcast Pipeline**: Decouple UI state, control plane (`openmix-core`), real-time audio (`openmix-audio`), and GPU compositing (`openmix-compositor`) via lock-free channels and immutable snapshots.
2. **Zero-Allocation Hot Paths**: Audio callback threads and per-frame GPU submission loops must not allocate or block on I/O.
3. **Cross-Platform First, Windows Broadcast Excellence**: Target Windows first (DirectX 12/Vulkan via `wgpu`, WASAPI/ASIO, Media Foundation/FFmpeg hwaccel) while keeping core crates portable to Linux/macOS.
4. **Protocol Interoperability**: Provide clean, well-documented HTTP/XML, TCP tally/shortcut, and WebSocket APIs so existing broadcast controllers (Stream Deck, Companion, MIDI/OSC tools) can control OpenMix smoothly.

## Crate Dependency Graph

```text
                  +---------------+
                  |  openmix-app  |
                  +-------+-------+
                          |
       +------------------+------------------+
       |                                     |
+------v------+                       +------v------+
| openmix-ui  |                       | openmix-api |
+------+------+                       +------+------+
       |                                     |
       +---------+---------------+-----------+
                 |               |
         +-------v-------+ +-----v--------------+
         | openmix-video | | openmix-compositor |
         +-------+-------+ +-----+--------------+
                 |               |
                 |  +------------v--+
                 |  | openmix-audio |
                 |  +-------+-------+
                 |          |
                 +----+-----+
                      |
               +------v-------+
               | openmix-core |
               +--------------+
```

## Milestone Roadmap

- **M0 — Foundation**: Workspace setup, CI, clean-room specs for core state machine, HTTP/XML API, audio bus routing, and GPU compositor graph.
- **M1 — Headless Switcher Core**: `openmix-core` state engine + `openmix-api` HTTP/XML + TCP control server + automated integration tests.
- **M2 — GPU Compositor & Video Engine**: `openmix-compositor` (`wgpu`) with Preview/Program, Cut/Fade/Merge/Wipe transitions, 4 overlay channels, test-pattern & FFmpeg file/camera inputs.
- **M3 — Real-Time Audio Mixer**: `openmix-audio` with Master + A–G buses, per-input gain/pan/mute/solo/AFV, peak/RMS metering, and WASAPI output.
- **M4 — Broadcast UI & Streaming/Recording**: `openmix-ui` desktop studio interface + RTMP/SRT output + local recording.
