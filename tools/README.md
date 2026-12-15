# OpenMix Operational & Certification Tools

This directory contains repeatable verification and certification tools for OpenMix `v1.0.0`.

## Broadcast Soak Certification Harness (`tools/soak_certify.ps1`)

Implements the repeatable **4+ Hour Continuous Broadcast Soak Certification** workflow defined in [`docs/specs/14-v100-contracts-macos-packaging-soak.md`](../docs/specs/14-v100-contracts-macos-packaging-soak.md) (Section 5) against the frozen API v1 contract ([`docs/contracts/api-v1.md`](../docs/contracts/api-v1.md)).

### Prerequisites

- **Windows PowerShell 5.1** (`powershell.exe` — script is strictly 5.1-compatible).
- Built release binary `openmix.exe` supporting `--stream-url` (and optionally sibling `openmix-call-server.exe`).
- `ffmpeg` and `ffprobe` available on `PATH` (SRT protocol support required for local loopback SRT mode).

### Quick Usage

**1. 60-Second Smoke Test (recommended before a 4-hour run):**

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\soak_certify.ps1 `
    -OpenMixExe .\target\release\openmix.exe `
    -DurationSeconds 60 `
    -SmokeMode
```

> `-SmokeMode` (alias `-AllowSmokePass`) runs all workload, shutdown, media, and stability checks with a proportional 25% warmup and outputs `SMOKE_PASS` (`certified_v100: false`). Without `-SmokeMode`, certification mode strictly enforces `>= 14400s` (4.0 hours) and `900s` (15 min) warmup so a short run can never falsely certify `v1.0.0`.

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
    -Fps 60 `
    -SmokeMode
```

### Parameters

| Parameter | Default | Description |
|---|---|---|
| `-OpenMixExe` | `I:\OpenMix\openmix\target\release\openmix.exe` | Path to the `openmix.exe` release binary. |
| `-CallServerExe` | Sibling `openmix-call-server.exe` (if present) | Path to `openmix-call-server.exe` for local signaling checks. |
| `-DurationSeconds` | `14400` (4 hours) | Continuous broadcast duration in seconds (`15`..`604800`). |
| `-SampleIntervalSeconds` | `30` (auto-clamped for short runs) | Telemetry and `/api/v1/diagnostics` polling interval. |
| `-SwitchIntervalSeconds` | `12` | Automated Cut/Fade/Wipe/Slide switching & live JSON score update cadence. |
| `-Resolution` | `1920x1080` | Production canvas resolution (`1920x1080` or `3840x2160`). |
| `-Fps` | `60` | Production frame rate (`num/1`). |
| `-HttpPort` | `18088` | Loopback HTTP API port (isolated from default Studio port `8088`). |
| `-TcpPort` | `18099` | Loopback TCP Tally/Activators port. |
| `-CallPort` | `18910` | Loopback `openmix-call-server` port. |
| `-SrtPort` | `19001` | Local `ffmpeg` SRT listener port for outbound SRT egress Channel 1. |
| `-SrtUrl` | *(empty — local loopback)* | Optional external outbound SRT/RTMP destination passed to `--stream-url`. |
| `-OutputDir` | `soak-run-<yyyyMMdd-HHmmss>` | Fresh output directory (harness fails closed if pre-existing media or `.omxr` files exist). |
| `-SmokeMode` | `$false` | Alias `-AllowSmokePass`. Enables short smoke tests (`SMOKE_PASS`, `certified_v100 = false`). |
| `-SkipIso` | `$false` | Disable multi-input ISO MKV recording. |
| `-SkipReplay` | `$false` | Disable 4-camera Disk (`.omxr`) Instant Replay buffer and periodic mark/playback cycles. |
| `-SkipSrt` | `$false` | Disable outbound SRT egress (`--stream-url`) and mid-soak reconnect verification. |
| `-SkipCall` | `$false` | Disable local `openmix-call-server` and Call slot creation/rotation. |
| `-SkipVcam` | `$false` | Disable Virtual Camera output (`POST /api/v1/outputs/virtual-camera`). |

### Active Broadcast Workload

During the soak window the harness generates ephemeral random `OPENMIX_API_TOKEN` and `HOST_API_KEY` credentials (never logged or persisted) and drives the full studio via `/api/v1/*`:

1. **4+ Switching Sources + Animated Live Scoreboard:** Default SMPTE Bars + Moving Test Pattern (with audio test signal) + animated Checkerboard + animated Grid + `builtin://scoreboard` title bound via `/api/v1/data-sources` and `/api/v1/data-bindings` to an atomically replaced `live-score.json`.
2. **Continuous Switching & Overlays:** Alternates `Cut`, `Fade`, `Wipe`, and `Slide` transitions every `-SwitchIntervalSeconds`, toggles Overlay 1 with title intro/outro animations, and updates live scoreboard JSON atomically.
3. **Instant Replay Disk Store (`.omxr`):** Configures a 4-camera, 60-second `720p` Disk rolling buffer under `<OutputDir>\replay-store`, periodically marks `-5s` highlights, plays them to air briefly, stops playback, explicitly issues `POST /api/v1/replay/channel/a/transport` with `{"action":"return_to_live"}` to return Main Program back to live, and clears Bank 1 to verify continuous rolling segment reclamation.
4. **Simultaneous Outputs & Outbound SRT Reconnect:** Main Program MKV recording (`<OutputDir>\recordings\OpenMix_*.mkv`), 2-input ISO MKV recording (`*_ISO_Slot*.mkv`), Virtual Camera output, local OpenMix Call room/slot signaling with periodic invite rotation, and real outbound SRT egress Channel 1 configured via `--stream-url` against a local `ffmpeg` SRT listener (restarted mid-soak at ~50% duration for 3s to verify outbound Channel 1 reconnects back to `Live`).
5. **Fail-Closed Clean Shutdown:** Freezes broadcast elapsed duration before shutdown, stops all outputs via API v1 (failing Gate 1 on any stop error or flush timeout), waits for all outputs to report inactive and all recursive descendant `ffmpeg.exe` writers to exit, delivers an isolated `CTRL_C_EVENT` to `openmix.exe`, and verifies zero orphaned descendants (via fail-closed `Win32_Process` recursive tree walk) and zero leftover `.omxr` segments.

### Output Artifacts

Each run writes into `<OutputDir>`:

- `soak-metrics.csv` — Periodic time-series telemetry (`WorkingSet64`, exact `WorkingSetPrivate` Private Working Set, `PrivateMemorySize64`, handle/thread counts, CPU%, recursive descendant `ffmpeg.exe` stats, `.omxr` file count & MiB, and `/api/v1/diagnostics` fields).
- `soak-report.json` — Machine-readable certification payload (`run_mode`, `overall_result`, `certified_v100`, `smoke_pass`, OLS linear regression slopes, `ffprobe`/`ffmpeg` media audit results, and all 6 pass/fail gates).
- `soak-summary.md` — Formatted Markdown summary ready to embed into `docs/SOAK_CERTIFICATION_v1.0.0.md`.
- `recordings/` — Newly finalized Program MKV and ISO MKV files.
- `logs/` — Redirected stdout/stderr logs for `openmix.exe`, `openmix-call-server.exe`, and local `ffmpeg` SRT listener.

### Certification Pass/Fail Gates (SPEC-14 Section 5.2)

The harness exits with code **`0`** only on `CERTIFIED_PASS` (all 6 gates PASS in certification mode with `>= 14400s` broadcast duration) or `SMOKE_PASS` (all 6 gates PASS with `-SmokeMode`); otherwise exits `1`:

1. **Zero Crashes / Full Duration / Full Workload / SRT Egress / Clean Shutdown:** Same `openmix.exe` PID throughout, broadcast duration `>= 14400s` (or `DurationSeconds` in `-SmokeMode`), all subsystems enabled in certification mode (no `-Skip*` flags), outbound SRT egress Channel 1 verified `Live` + mid-soak reconnect verified with non-zero post-restart media frames on the replacement listener, zero API stop/flush errors, clean `exit 0`, `0` orphaned descendants (including tracked `(PID, CreationDate)` surviving grandchildren via fail-closed `Win32_Process` walk), `0` leftover `.omxr` files.
2. **Memory Stability (Zero Leak):** `0` OS metric read failures, `>= 3` valid post-warmup samples (`900s` warmup in certification mode; 25% in `-SmokeMode`; no fallback to pre-warmup samples), Private Working Set (`WorkingSetPrivate`) OLS slope `<= 10.0 MiB/hour`, and peak RSS `< 2048 MiB` (`< 2.0 GiB`).
3. **Handle & Thread Stability:** `>= 3` valid post-warmup samples and bounded post-warmup OS handle and thread counts (zero unbounded leaks).
4. **Media Integrity, Coverage & A/V Sync:** Fresh empty `recordings/` and `replay-store/` directories (fail-closed preflight); every Program MKV and ISO MKV passes `ffprobe` and `ffmpeg -v error -xerror -f null -` with `0` decode errors, has explicit per-stream video duration `>= 85%` of broadcast duration (no container `format.duration` fallback), has valid video FPS within `±0.5%` of target FPS, and has verifiable per-stream video & audio durations with A/V delta `<= 250 ms`.
5. **Bounded Replay Disk Store:** Rolling `.omxr` store remains bounded during the run and leaves `0` segments after clean shutdown.
6. **API Responsiveness:** `100%` HTTP `200 OK` responses on `GET /api/v1/health` and `GET /api/v1/diagnostics` with `X-OpenMix-Api-Version: 1` verified.
