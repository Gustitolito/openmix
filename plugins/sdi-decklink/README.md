# DeckLink SDI scaffold (`openmix_plugin_decklink`)

Reference scaffold for Blackmagic DeckLink cards. ID `openmix.sdi.decklink`, protocol `PROTOCOL_SDI`, capabilities `CAP_HARDWARE_SDI_SOURCE | CAP_HARDWARE_SDI_SINK | CAP_TALLY`.

OpenMix contains no DeckLink SDK file. The scaffold probes for the Desktop Video runtime (`OPENMIX_DECKLINK_LIBRARY`, `DeckLinkAPI64.dll`, `libDeckLinkAPI.so` or `/Library/Frameworks/DeckLinkAPI.framework/DeckLinkAPI`) and reports `runtime not installed` or `Desktop Video detected; device binding not built` in its display name. Card control uses the vendor's C++ interfaces. Integrators who hold the SDK implement the `device_*` hooks in `openmix_plugin_decklink.c` in their own build. Until then discovery is empty and opening a stream fails cleanly.

The scaffold already maps playout pixels:

- `PIXEL_UYVY` (8-bit 4:2:2) is expanded to 10-bit.
- `PIXEL_P010LE` (10-bit 4:2:0, MSB aligned) is converted to 4:2:2 by repeating chroma lines.
- Both are packed as v210: six pixels per four little-endian 32-bit words, rows padded to 128 bytes.

## Build

```sh
cmake -S plugins/sdi-decklink -B build/decklink && cmake --build build/decklink --config Release
```

Add `-DOPENMIX_DECKLINK_NULL_DEVICE=ON` for a discard device that accepts playout, which the conformance tests use.
