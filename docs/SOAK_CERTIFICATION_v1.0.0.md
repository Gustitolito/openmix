# OpenMix `v1.0.0` — 4+ Hour Continuous Broadcast Soak Certification

- **Certification Status:** **CERTIFIED PASS (`v1.0.0`)**
- **Run Mode:** `certification` (all 6 `SPEC-14` Section 5.2 gates enforced; zero `-Skip*` flags)
- **Tested Binary:** `openmix.exe` (`--release`, commit `3676fe5`, API `v1.0`, Preset Schema `v1`) + `openmix-call-server.exe`
- **Broadcast Window:** `2026-12-15T08:50:44Z` → `2026-12-15T12:51:53Z` (**`14,460.01 s`** continuous broadcast — **4h 01m 00s**; exhaustive media audit completed at `13:17:50Z`)
- **Hardware Under Test:**
  - **OS:** Windows 11 (`x86_64-pc-windows-msvc`)
  - **CPU / RAM:** AMD Ryzen 5 4500 6-Core (12 logical threads), `15.9 GiB` RAM
  - **GPU:** NVIDIA GeForce RTX 3080 (`wgpu` Direct3D 12 + `h264_nvenc`)
- **Canvas:** `1920x1080` @ `60.000 fps`, `48 kHz` stereo audio
- **Harness:** [`tools/soak_certify.ps1`](../tools/soak_certify.ps1)

---

## 1. Certification Gates (`SPEC-14` Section 5.2)

| # | Gate | Verdict | Measured Result |
|---:|---|---|---|
| 1 | **Zero Crashes / Full Duration (`>= 14,400 s`) / SRT Egress / Clean Shutdown** | **PASS** | Single PID `40856` ran continuously for `14,460.0 s`, clean `CTRL_C_EVENT` exit `0`, `0` orphaned descendants (`13` tracked observed, CIM OK), `0` leftover `.omxr` files, outbound SRT Channel 1 `Live` + mid-soak reconnect **verified (`256` frames decoded on replacement listener)** |
| 2 | **Memory Stability (Post-Warmup Private WS `<= 10.0 MiB/hr`, Peak RSS `< 2 GiB`)** | **PASS** | Post-warmup Private Working Set slope **`5.57 MiB/hr`** (`n = 449` valid samples after `900 s` warmup; plateaued at `861.73–861.74 MiB` across the final 90 minutes), peak RSS **`1,057.8 MiB`**, `0` metric sample errors |
| 3 | **Handle & Thread Stability** | **PASS** | Post-warmup handle delta **`+4`** (`1.1/hr`), thread delta **`+1`**, peak `685` handles / `61` threads |
| 4 | **Media Integrity, Coverage (`>= 85%`) & A/V Sync (`<= 250 ms`)** | **PASS** | `1` Program MKV + `2` ISO MKVs (`9.21 GiB` total), **`0` decode errors** under exhaustive `ffmpeg -v error -xerror -f null -`, exact **`60.000 fps`**, `100.0%` duration coverage, **`21.0 ms`** Program A/V stream delta over 4h+ |
| 5 | **Bounded Replay Disk Store (`.omxr`)** | **PASS** | Peak `60` files (`378.9 MiB`) across 60s rolling 4-camera Disk store, post-warmup slope **`0.36 MiB/hr`**, **`0` leftovers** after shutdown |
| 6 | **API Responsiveness (`100%` `200 OK`)** | **PASS** | `GET /api/v1/health`: **`479 / 479 (100%)`**, `GET /api/v1/diagnostics`: **`479 / 479 (100%)`**, `X-OpenMix-Api-Version: 1` verified |

---

## 2. Concurrent Broadcast Workload Exercised

All production subsystems ran concurrently for the entire 4h 01m window:
- **Live Switching & Overlays:** `940` live Cut / Fade / Wipe / Slide transitions and Overlay 1 toggles.
- **Animated Titles & Live Data Sources:** `940` atomic JSON scoreboard updates bound live to the `Scoreboard` SVG title template.
- **Instant Replay (4-Camera Disk `.omxr`):** Continuous 720p rolling 60s capture across 4 studio cameras, `318` quick-mark / playback / explicit `return_to_live` cycles (`0` return errors).
- **OpenMix Call Signaling:** Live `openmix-call-server` integration with `119` periodic invite token rotations and slot status verifications.
- **Outbound SRT Egress & Reconnect Recovery:** Channel 1 NVENC SRT stream verified `Live` throughout; at `t = 7,230.4 s` (2h midpoint) the local SRT listener was halted for `3 s` and restarted — Channel 1 automatically recovered to `Live` with **`256` decoded video frames** (`4.28 s` media) confirmed on the replacement listener.
- **Virtual Camera Output:** Active continuously (`NV12`, Program route) throughout the 4h+ window.
- **System Resource Profile:** Average system CPU **`55.8%`** across `openmix.exe` + 5 concurrent FFmpeg workers (Program MKV, 2× ISO MKV, SRT egress, SRT listener) + 4-camera Replay JPEG pool.

---

## 3. Exhaustive Media Integrity Audit (`ffprobe` + `ffmpeg -v error -xerror`)

Every single frame of all three 4+ hour Matroska recordings was decoded end-to-end with `ffmpeg -v error -xerror -f null -`:

| Role | File | Size (MiB) | Video | FPS | Video Dur (s) | Audio | Audio Dur (s) | A/V Delta (ms) | Decode Errors |
|---|---|---:|---|---:|---:|---|---:|---:|---:|
| Program | `OpenMix_2026-12-15_08-50-48_0001.mkv` | `2,698.50` | `h264 1920x1080` | `60.000` | `14,465.58` | `aac 48000Hz 2ch` | `14,465.61` | **`21.0`** | **`0`** |
| ISO 1 | `2026-12-15_08-50-48_ISO_Slot1_SMPTE Color Bars_0001.mkv` | `138.82` | `h264 1920x1080` | `60.000` | `14,465.85` | none | n/a | n/a | **`0`** |
| ISO 2 | `2026-12-15_08-50-48_ISO_Slot2_Moving Test Pattern_0001.mkv` | `6,371.83` | `h264 1920x1080` | `60.000` | `14,465.85` | none | n/a | n/a | **`0`** |

### Supplementary 4K60 Hardware Verification (`3840x2160 @ 60 fps`)
Prior to the 4h 1080p60 certification run, a 2-minute `3840x2160 @ 60 fps` multi-output smoke verification was executed on the same RTX 3080 (`h264_nvenc`):
- Program MKV (`OpenMix_2026-12-15_08-34-12_0001.mkv`): **`h264 3840x2160 @ 60.000 fps`**, `aac 48000Hz 2ch`, **`21.0 ms`** A/V delta, **`0`** decode errors.
- Outbound 4K60 SRT egress reconnect verified (**`281`** post-restart decoded frames), clean `CTRL_C_EVENT` exit `0`, **`0`** orphaned descendants, **`0`** `.omxr` leftovers.
- During preflight profiling, unbuffered row-by-row pipe writes for strided pooled ISO frames were identified and fixed via a `1 MiB` `BufWriter` in `crates/openmix-video/src/recording.rs` (`3676fe5`), bringing both concurrent 1080p60 ISO writers to full `60.000 fps` (`14,465.85 s` / `100.0%` coverage).
