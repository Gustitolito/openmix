# OpenMix media plugins

A media plugin connects a network stream, a capture device or an external output to OpenMix. Use the [C99 header](plugin-sdk/openmix_plugin_v1.h) and the [two-by-two tally camera](plugin-sdk/example.c) as a starting point. Both are Apache-2.0. Build adapters for NDI, SDI or other hardware in a separate project. Obtain any necessary vendor libraries and redistribution rights independently.

## Build and load the example

Run from the repository root with the same architecture as the host. In a Visual Studio developer prompt on Windows, run

```bat
mkdir plugins
cl /LD /W4 docs\plugin-sdk\example.c /Fe:plugins\openmix_plugin_demo.dll
set OPENMIX_PLUGIN_DIRS=%CD%\plugins
```

On Linux, run

```sh
mkdir -p plugins
cc -std=c99 -Wall -Wextra -fPIC -shared docs/plugin-sdk/example.c -o plugins/libopenmix_plugin_demo.so
export OPENMIX_PLUGIN_DIRS="$PWD/plugins"
```

Start the host from the same shell. By default the registry checks the environment paths in order (semicolon on Windows, colon on Linux), the executable's `plugins` directory, then `%LOCALAPPDATA%\OpenMix\plugins` or `$XDG_DATA_HOME/openmix/plugins` (normally `~/.local/share/openmix/plugins`). Embedders can replace that list with `VideoEngineBuilder::with_plugin_dirs`. Only trusted directories should be writable by plugin installers. Loading a native library executes code with the host's privileges, including library initializers. ABI checks cannot sandbox native code.

Read `VideoEngine::plugin_status()` after startup for loaded metadata, diagnostics and discovered URLs. Dispatch `VideoCommand::RescanPlugins` to scan again. Active handles keep their original library loaded through close. Stop those streams and restart the host before replacing a loaded DLL.

To open the example, use a `NetworkStream` input with `StreamProtocol::Custom` and `example://camera`. Program lights the red channel and Preview lights green. The test camera sends one silent stereo pair per poll to illustrate ownership. A production source should supply the full elapsed audio interval. For in-process tests register `Arc::new(LoopbackMediaPlugin::default())` via `with_plugin`, use `loopback://local` and route a `NetworkPlugin(StreamProtocol::Custom)` sink to it.

## Implement ABI v1

- Export the unmangled C function `openmix_plugin_v1_entry`. Return a naturally aligned, static table with `abi_version = OPENMIX_PLUGIN_ABI_VERSION` and `struct_size = sizeof(OpenMixPluginVTable)`. Keep the two leading 32-bit fields stable. Zero optional callbacks. Use the platform C calling convention and native pointer size. Never unwind across the ABI.
- Supply `get_info`, `init` and `shutdown`. All strings are NUL-terminated UTF-8. Metadata strings live until unload. Return a stable, unique plugin ID and one protocol number. NDI is 1, WebRTC is 2, SDI is 3 and custom is 100. OR the supported capability flags. The host passes NULL as the reserved host context. Return a non-null private context on success.
- Discovery invokes the callback synchronously for each name and URL. Never retain its user pointer. Discovery and open operations may run concurrently. Support multiple plugin instances during a rescan. Per-stream calls are serialized and handles may move between threads. Stop and join workers before freeing their context. The host closes each successful open once before shutdown.
- For network or hardware ingest, implement `open_source`, `poll_source_video` and `close_source`. Copy the URL before returning, honor the requested latency in milliseconds, and keep device or network waits on a worker. Poll returns 1 for a frame, 0 when empty and a negative value on failure. Supply optional stereo audio via `poll_source_audio`. With `CAP_TALLY`, implement `set_source_tally` with independent Program and Preview bytes (0 or 1).
- For playout, advertise `CAP_NETWORK_SINK` or `CAP_HARDWARE_SDI_SINK` and implement open, video push and close. Copy the target and requested format during open. Select `NetworkPlugin(protocol)` or `HardwareSdiPlugin` in the output configuration. The frame descriptor gives the actual format, so convert on your worker as necessary. Push and discovery return zero on success and negative values on failure. Queue bounded copies before returning from push. Never retain host buffers.
- Video uses tightly packed planes in the order given by the pixel format. RGBA8 and BGRA8 are four bytes per pixel. NV12 is Y then interleaved UV, YUV420P is Y then U then V, and P010LE is NV12 with 16-bit little-endian words. UYVY and YUY2 use two bytes per pixel. Use even subsampled dimensions. Set byte length and nanosecond PTS. The host presents input frames on its master clock.
- Audio consists of aligned interleaved native `float` samples. Ingest uses 48 kHz stereo. The sample count includes both channels and the offset counts stereo frames. A polled buffer stays readable until the next call on that source. The host copies it and never frees it.

Run `cargo test -p openmix-video plugins::tests` to compile the example with the platform C compiler and verify ABI rejection, discovery, buffer lifetime, loopback and tally.
