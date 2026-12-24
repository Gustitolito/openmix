# OMT via libomt (`openmix_plugin_omt`)

Reference adapter from the OpenMix plugin ABI v1 to the open-source [libomt](https://github.com/openmediatransport) runtime (MIT). ID `openmix.omt.libomt`, protocol `PROTOCOL_OMT`, capabilities `CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY`.

## Runtime lookup

1. `OPENMIX_LIBOMT_PATH`: full path to the library.
2. `OPENMIX_LIBOMT_DIR`: directory containing `libomt.dll`, `libomt.so` or `libomt.dylib`.
3. The OS loader search path.

The display name reports `libomt loaded`, `runtime not installed` or missing exports.

## Mapping

| OpenMix | libomt |
| --- | --- |
| Discovery | `omt_discovery_getaddresses`; each address becomes `libomt:<percent-encoded address>` |
| `open_source` | `omt_receive_create` with video, audio and metadata, preferring UYVY or BGRA. Accepts `libomt:<address>` and `omt://host:port[/name]` |
| Video | BGRA becomes `PIXEL_BGRA8` with straight alpha (premultiplied frames are converted, frames without the alpha flag become opaque). UYVY becomes `PIXEL_UYVY`. Padded strides are repacked |
| Audio | 48 kHz planar float (`FPA1`) becomes interleaved stereo. Mono is duplicated |
| Tally | `omt_receive_settally` with independent Program and Preview |
| `open_sink` | `omt_send_create` with the output target name. BGRA8, RGBA8 (swizzled), UYVY and NV12 video and stereo audio go through `omt_send`. `omt://ip:port/name` targets are declined (`libomt` cannot bind an address), so OpenMix falls back to its built-in transport, which binds exactly that address |

The binding declares only the subset of the libomt C API it calls. Check the declarations at the top of `openmix_plugin_omt.c` against the libomt release you install.

## Build

```sh
cmake -S plugins/omt-libomt -B build/omt && cmake --build build/omt --config Release
```

Add `-DOPENMIX_OMT_TEST_STUB=ON` to build against the in-process test pattern (2x2 BGRA with alpha 0, 128, 255 and 64, planar stereo audio, tally shown in the blue and green channels). Copy the resulting `openmix_plugin_omt.dll`, `libopenmix_plugin_omt.so` or `libopenmix_plugin_omt.dylib` into an OpenMix plugin directory.
