# OpenMix reference plugins

Clean-room, Apache-2.0 C99 adapters for the [plugin ABI v1](../docs/plugin-sdk/openmix_plugin_v1.h). Each one loads an optional vendor runtime at run time with `LoadLibraryA` or `dlopen`. No vendor SDK header, library or binary is part of this repository, and none is needed to build them. Without the runtime a plugin still loads, shows the reason in its display name, discovers nothing and refuses to open streams.

| Directory | Library | Protocol | Capabilities | Optional runtime |
| --- | --- | --- | --- | --- |
| [`omt-libomt`](omt-libomt) | `openmix_plugin_omt` | `PROTOCOL_OMT` (4) | network source, sink, tally | libomt (MIT) |
| [`ndi-bridge`](ndi-bridge) | `openmix_plugin_ndi` | `PROTOCOL_NDI` (1) | network source, sink, tally | NDI Runtime |
| [`sdi-decklink`](sdi-decklink) | `openmix_plugin_decklink` | `PROTOCOL_SDI` (3) | SDI source, sink, tally | Blackmagic Desktop Video |

OpenMix already ships a built-in Open Media Transport implementation (`openmix.omt.builtin`). When the native OMT plugin is installed and can open a stream, it takes precedence. Both stay listed in **Settings → Plugins** and `GET /api/v1/plugins`.

## Build

```sh
cmake -S plugins -B build/plugins -DCMAKE_BUILD_TYPE=Release
cmake --build build/plugins --config Release
cmake --install build/plugins --prefix "$HOME/.local/share/openmix"   # Linux
```

On Windows install into `%LOCALAPPDATA%\OpenMix` (the libraries land in its `plugins` folder) or point `OPENMIX_PLUGIN_DIRS` at the build output. On macOS use `~/Library/Application Support/OpenMix`. Build one adapter alone with `cmake -S plugins/ndi-bridge -B build/ndi`.

Test options: `-DOPENMIX_OMT_TEST_STUB=ON` replaces libomt by an in-process test pattern, and `-DOPENMIX_DECKLINK_NULL_DEVICE=ON` adds a discard playout device. The OpenMix test suite compiles every adapter with the host C compiler and checks ABI conformance: `cargo test -p openmix-video plugins::tests`.

See [the plugin guide](../docs/PLUGIN_DEVELOPMENT.md) for the ABI rules.
