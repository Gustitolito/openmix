## OpenMix Studio

Control an **OpenMix** studio instance over its native **HTTP/JSON v1** (`:8088`) and **TCP Tally/Activators** (`:8099`) protocols.

### Connection Settings

- **Host / IP**: Defaults to `127.0.0.1` (OpenMix listens on loopback by default unless LAN binding is enabled in OpenMix settings).
- **HTTP API Port**: Default `8088`.
- **TCP Tally/Activators Port**: Default `8099`.
- **Authentication**:
  - **None**: Unauthenticated local studio.
  - **Bearer Token**: Sends `Authorization: Bearer <token>` over HTTP and `AUTH <token>` over TCP.
  - **Basic**: Sends `Authorization: Basic <base64(username:password)>` over HTTP and `AUTH <username>:<password>` over TCP.

If authentication fails (`401` or TCP `AUTH ER`), the connection enters **Authentication Failure** and pauses automatic retries until you update the credentials so OpenMix's TCP 3-attempt lockout is never triggered.

### Features

- **Switcher & Overlays**: Cut, Cut Direct, QuickPlay, 23 transition effects, Transition 1–4, Preview/Program selection across Main and Mix 2–4, Fade to Black, T-Bar fader, Reverse/Cancel transitions, and Overlays 1–8.
- **Audio Mixer**: Input mute, AFV, solo, absolute/step volume, bus routing (`M`, `A`–`G`), and Master / Bus A–G mute, solo, and volume.
- **Broadcast Audio** lets you apply a DSP preset to an input or bus, toggle or explicitly enable ducking, and reset the live loudness measurement. Configure the sidechain rules and loudness target in the studio. The ducking feedback follows the global enable switch.
- **Outputs & Safety**: Recording start/stop/pause, Streaming (all or channels 1–3), External output, Virtual Camera, ISO Recorder (`MultiCorder`), Fullscreen 1 & 2, and Preflight readiness feedbacks/variables.
- **Media, Replay, Titles, Data & PTZ**: Playback transport, playlist selection, Instant Replay marking/playback/banks/cameras, title animation phases, live data source row navigation/refresh, and PTZ movement/presets.
- **Optional v1.2.0 Extensions**: Media cue jumps (`JumpToCue`, `NextCue`, `PreviousCue`) and Live Show Rundown (`GO`, `HOLD`, `SKIP`, `Auto-Advance`, `SelectNext`, `Stop`, cue/show timers & feedbacks) are enabled automatically when advertised by the connected OpenMix server.
