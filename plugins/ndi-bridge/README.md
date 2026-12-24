# NDI bridge (`openmix_plugin_ndi`)

Reference adapter from the OpenMix plugin ABI v1 to an NDI runtime that the user installs separately. ID `openmix.ndi.bridge`, protocol `PROTOCOL_NDI`, capabilities `CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY`.

OpenMix contains no NDI SDK header, library or binary. The adapter declares its own minimal C typedefs for the runtime entry points it calls and loads the runtime at run time. Obtain the runtime, and any rights to redistribute it, from its vendor. NDI is a trademark of its owner.

## Runtime lookup

1. `OPENMIX_NDI_LIBRARY`: full path to the runtime library.
2. `NDI_RUNTIME_DIR_V6`, then `NDI_RUNTIME_DIR_V5`: directories set by the runtime installer.
3. The OS loader search path: `Processing.NDI.Lib.x64.dll`, `libndi.so.6`, `libndi.so.5`, `libndi.so` or `libndi.dylib`.

The display name reports `NDI runtime loaded` or `runtime not installed`.

## Mapping

- Discovery lists sources on the local network as `ndi://<percent-encoded source name>` and waits at most 250 ms.
- Receivers request UYVY for opaque and BGRA for alpha video. BGRA and RGBA keep straight alpha. BGRX and RGBX become opaque. Padded strides are repacked.
- 48 kHz planar float audio becomes interleaved stereo. Other rates are skipped.
- Tally sends independent Program and Preview flags.
- Outputs publish BGRA8, RGBA8, UYVY or NV12 video and stereo audio under the output target name.

## Build

```sh
cmake -S plugins/ndi-bridge -B build/ndi && cmake --build build/ndi --config Release
```
