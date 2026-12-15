# OpenMix Operational & Certification Tools

This directory contains repeatable verification and certification tools for OpenMix `v1.0.0`.

## Broadcast Soak Certification Harness (`tools/soak_certify.ps1`)

Implements the repeatable **4+ Hour Continuous Broadcast Soak Certification** workflow defined in [`docs/specs/14-v100-contracts-macos-packaging-soak.md`](../docs/specs/14-v100-contracts-macos-packaging-soak.md) (Section 5) against the frozen API v1 contract ([`docs/contracts/api-v1.md`](../docs/contracts/api-v1.md)).

### Prerequisites

- **Windows PowerShell 5.1** (`powershell.exe` — script is strictly 5.1-compatible).
- Built release binary `openmix.exe` (and optionally sibling `openmix-call-server.exe`).
- `ffmpeg` and `ffprobe` available on `PATH` (SRT protocol support recommended for loopback SRT testing).

### Quick Usage

**1. 60-Second Smoke Test (recommended before a 4-hour run):**

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\soak_certify.ps1 `
    -OpenMixExe .\target\release\openmix.exe `
    -DurationSeconds 60
```

> When `-DurationSeconds <= 180`, `-SampleIntervalSeconds` automatically clamps to `10` seconds unless explicitly overridden.

**2. Full 4-Hour (`14400s`) Production Certification Run (1080p60):**

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\soak_certify.ps1 `
    -OpenMixExe .\target\release\openmix.exe `
    -DurationSeconds 14400 `
    -Resolution 1920x1080 `
    -Fps 60 `
    -OutputDir .\soak-v100-4h
```

**3. 4K60 Stress Burst (3840x2160 @ 60fps):**

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\soak_certify.ps1 `
    -OpenMixExe .\target\release\openmix.exe `
    -DurationSeconds 900 `
    -Resolution 3840x2160 `
    -Fps 60
```

### Parameters

| Parameter | Default | Description |
|---|---|---|
| `-OpenMixExe` | `I:\OpenMix\openmix\target\release\openmix.exe` | Path to the `openmix.exe` release binary. |
| `-CallServerExe` | Sibling `openmix-call-server.exe` (if present) | Path to `openmix-call-server.exe` for local signaling checks. |
| `-DurationSeconds` | `14400` (4 hours) | Continuous soak duration in seconds (`15`..`604800`). |
| `-SampleIntervalSeconds` | `30` (`10` if `DurationSeconds <= 180`) | Telemetry and `/api/v1/diagnostics` polling interval. |
| `-SwitchIntervalSeconds` | `12` | Automated Cut/Fade/Wipe/Slide switching & live JSON score update cadence. |
| `-Resolution` | `1920x1080` | Production canvas resolution (`1920x1080` or `3840x2160`). |
| `-Fps` | `60` | Production frame rate (`num/1`). |
| `-HttpPort` | `18088` | Loopback HTTP API port (isolated from default Studio port `8088`). |
| `-TcpPort` | `18099` | Loopback TCP Tally/Activators port. |
| `-CallPort` | `18910` | Loopback `openmix-call-server` port. |
| `-SrtPort` | `19001` | Local `ffmpeg` SRT listener port (`SrtPort+1` used for loopback SRT ingest feed). |
| `-SrtUrl` | *(empty — local loopback)* | Optional external SRT URL (e.g., MediaMTX). |
| `-OutputDir` | `soak-run-<yyyyMMdd-HHmmss>` | Output directory for recordings, replay store, logs, CSV, JSON, and Markdown reports. |
| `-SkipIso` | `$false` | Disable multi-input ISO MKV recording. |
| `-SkipReplay` | `$false` | Disable 4-camera Disk (`.omxr`) Instant Replay buffer and periodic mark/playback cycles. |
| `-SkipSrt` | `$false` | Disable SRT listener/feeder and mid-soak reconnect test. |
| `-SkipCall` | `$false` | Disable local `openmix-call-server` and Call slot creation/rotation. |
| `-SkipVcam` | `$false` | Disable Virtual Camera output (`POST /api/v1/outputs/virtual-camera`). |

### Active Broadcast Workload

During the soak window the harness generates ephemeral random `OPENMIX_API_TOKEN` and `HOST_API_KEY` credentials (never logged or persisted) and drives the full studio via `/api/v1/*`:

1. **4+ Switching Sources + Animated Live Scoreboard:** Default SMPTE Bars + Moving Test Pattern (with audio test signal) + animated Checkerboard + animated Grid + `builtin://scoreboard` title bound via `/api/v1/data-sources` and `/api/v1/data-bindings` to an atomically replaced `live-score.json`.
2. **Continuous Switching & Overlays:** Alternates `Cut`, `Fade`, `Wipe`, and `Slide` transitions every `-SwitchIntervalSeconds`, toggles Overlay 1 with title intro/outro animations, and updates live scoreboard JSON atomically.
3. **Instant Replay Disk Store (`.omxr`):** Configures a 4-camera, 60-second `720p` Disk rolling buffer under `<OutputDir>\replay-store`, periodically marks `-5s` highlights, plays them to air briefly, returns to live, and clears Bank 1 to verify continuous rolling segment reclamation.
4. **Simultaneous Outputs:** Main Program MKV recording (`<OutputDir>\recordings\OpenMix_*.mkv`), 2-input ISO MKV recording (`*_ISO_Slot*.mkv`), Virtual Camera output, local OpenMix Call room/slot signaling with periodic invite rotation, and local SRT loopback with a mid-soak (~50%) listener restart to verify reconnect recovery.
5. **Clean Shutdown:** Stops all outputs via API v1, waits for FFmpeg writers to flush and close containers, sends an isolated `CTRL_C_EVENT` to `openmix.exe` for graceful `StudioRuntime::shutdown()`, and verifies zero orphaned `ffmpeg.exe` children and zero leftover `.omxr` segments.

### Output Artifacts

Each run writes into `<OutputDir>`:

- `soak-metrics.csv` — Periodic time-series telemetry (`WorkingSet64`, `PrivateMemorySize64`, handle/thread counts, CPU%, child `ffmpeg.exe` stats, `.omxr` file count & MiB, and `/api/v1/diagnostics` fields).
- `soak-report.json` — Machine-readable certification payload including OLS linear regression slopes, `ffprobe`/`ffmpeg` media audit results, and all 6 pass/fail gates.
- `soak-summary.md` — Formatted Markdown summary ready to embed into `docs/SOAK_CERTIFICATION_v1.0.0.md`.
- `recordings/` — Finalized Program MKV and ISO MKV files.
- `logs/` — Redirected stdout/stderr logs for `openmix.exe`, `openmix-call-server.exe`, and local `ffmpeg` SRT helpers.

### Certification Pass/Fail Gates (SPEC-14 Section 5.2)

The harness exits with code **`0`** only if **all 6 gates PASS** (non-zero otherwise):

1. **Zero Crashes / Zero Restarts & Clean Exit:** Same `openmix.exe` PID throughout, full elapsed duration, clean `exit 0`, `0` orphaned `ffmpeg.exe` children, `0` leftover `.omxr` files.
2. **Memory Stability (Zero Leak):** Post-warmup (`min(900s, 25% of duration)`) `PrivateMemorySize64` OLS growth slope `<= 10.0 MiB/hour` and peak `WorkingSet64` RSS `< 2048 MiB` (`< 2.0 GiB`).
3. **Handle & Thread Stability:** Bounded post-warmup OS handle and thread counts (zero unbounded leaks).
4. **Media Integrity & A/V Sync:** Every Program MKV and ISO MKV passes `ffprobe` and `ffmpeg -v error -xerror -f null -` with `0` decode errors, video frame rate within `±0.5%` of target FPS, and Program A/V duration delta `<= 250 ms`.
5. **Bounded Replay Disk Store:** Rolling `.omxr` store remains bounded during the run and leaves `0` segments after clean shutdown.
6. **API Responsiveness:** `100%` HTTP `200 OK` responses on `GET /api/v1/health` and `GET /api/v1/diagnostics` with `X-OpenMix-Api-Version: 1` verified.
