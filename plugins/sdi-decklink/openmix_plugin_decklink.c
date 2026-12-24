/* SPDX-License-Identifier: Apache-2.0
 * OpenMix reference plugin scaffold for Blackmagic DeckLink SDI cards.
 *
 * The vendor SDK is never included or linked. The plugin probes for the user-installed
 * Desktop Video runtime (DeckLinkAPI64.dll, libDeckLinkAPI.so or DeckLinkAPI.framework, or
 * OPENMIX_DECKLINK_LIBRARY) and reports what it found in its display name. Device control
 * itself is a COM-style C++ interface; integrators who hold the SDK connect it behind the
 * `device_*` hooks below in their own build. This file ships the host-facing ABI, the pixel
 * mapping (8-bit UYVY passthrough and P010LE -> 10-bit v210 packing) and clean diagnostics.
 *
 * OPENMIX_DECKLINK_NULL_DEVICE=1 builds a discard device so the conformance tests can drive
 * the playout mapping without hardware.
 */
#include "openmix_dynlib.h"
#include "openmix_plugin_v1.h"

static struct {
    omx_lib lib;
    int detected;
    char status[192];
    char display[256];
} g_runtime;

/* g_lock guards g_runtime, g_loaded and g_refs; the runtime is resident while at least one
 * init() context is alive. */
static omx_mutex g_lock = OMX_MUTEX_INIT;
static unsigned g_refs;
static int g_loaded;

static void probe(void) {
    static const char *const names[] = {
#if defined(_WIN32)
#if defined(_WIN64)
        "DeckLinkAPI64.dll",
#else
        "DeckLinkAPI.dll",
#endif
#elif defined(__APPLE__)
        "/Library/Frameworks/DeckLinkAPI.framework/DeckLinkAPI",
#else
        "libDeckLinkAPI.so",
#endif
        NULL};
    g_runtime.lib = omx_lib_find("OPENMIX_DECKLINK_LIBRARY", NULL, names, g_runtime.status,
                                 sizeof g_runtime.status);
    if (g_runtime.lib != NULL) {
        g_runtime.detected = 1;
        omx_copy(g_runtime.status, sizeof g_runtime.status,
                 "Desktop Video detected; device binding not built");
    }
#if defined(OPENMIX_DECKLINK_NULL_DEVICE)
    omx_copy(g_runtime.status, sizeof g_runtime.status, "null test device");
#endif
}

/* Callers hold g_lock. */
static void runtime_load(void) {
    if (g_loaded) return;
    probe();
    g_loaded = 1;
    /* The display name is published once: hosts keep the pointer for the plugin's lifetime. */
    if (g_runtime.display[0] == '\0') {
        snprintf(g_runtime.display, sizeof g_runtime.display, "DeckLink SDI (%s)",
                 g_runtime.status);
    }
}

/* Callers hold g_lock. Releases the detected Desktop Video runtime. */
static void runtime_unload(void) {
    omx_lib_close(g_runtime.lib);
    g_runtime.lib = NULL;
    g_runtime.detected = 0;
    g_loaded = 0;
}

static void runtime_acquire(void) {
    omx_mutex_lock(&g_lock);
    runtime_load();
    ++g_refs;
    omx_mutex_unlock(&g_lock);
}

static void runtime_release(void) {
    omx_mutex_lock(&g_lock);
    if (g_refs > 0 && --g_refs == 0) runtime_unload();
    omx_mutex_unlock(&g_lock);
}

/* ---- Device hooks. Replace with an SDK-backed implementation in an integrator build. ---- */
typedef struct Device {
    uint64_t frames;
} Device;

static Device *device_open_output(const char *target) {
#if defined(OPENMIX_DECKLINK_NULL_DEVICE)
    return target && target[0] ? (Device *)calloc(1, sizeof(Device)) : NULL;
#else
    (void)target;
    return NULL;
#endif
}

static int device_schedule_v210(Device *device, const uint32_t *words, uint32_t width,
                                uint32_t height, size_t row_bytes) {
    (void)words;
    (void)width;
    (void)height;
    (void)row_bytes;
    device->frames++;
    return 0;
}

static void device_close(Device *device) { free(device); }

/* ---- 10-bit v210 packing: 6 pixels in 4 little-endian words, rows padded to 128 bytes. ---- */
static size_t v210_row_bytes(uint32_t width) { return ((size_t)width + 47u) / 48u * 128u; }

static uint32_t v210_word(uint32_t a, uint32_t b, uint32_t c) {
    return (a & 0x3FFu) | ((b & 0x3FFu) << 10) | ((c & 0x3FFu) << 20);
}

/* Packs one 4:2:2 line given 10-bit sample accessors. */
static void pack_line(uint32_t *out, uint32_t width, const uint16_t *y, const uint16_t *cb,
                      const uint16_t *cr) {
    uint32_t x;
    for (x = 0; x < width; x += 6) {
        uint16_t py[6], pcb[3], pcr[3];
        uint32_t i;
        for (i = 0; i < 6; ++i) py[i] = x + i < width ? y[x + i] : 64;
        for (i = 0; i < 3; ++i) {
            uint32_t c = (x + 2 * i) / 2;
            pcb[i] = x + 2 * i < width ? cb[c] : 512;
            pcr[i] = x + 2 * i < width ? cr[c] : 512;
        }
        *out++ = v210_word(pcb[0], py[0], pcr[0]);
        *out++ = v210_word(py[1], pcb[1], py[2]);
        *out++ = v210_word(pcr[1], py[3], pcb[2]);
        *out++ = v210_word(py[4], pcr[2], py[5]);
    }
}

typedef struct Sink {
    Device *device;
    uint8_t *v210; /* malloc alignment suits 32-bit words */
    size_t v210_capacity;
    uint8_t *line;
    size_t line_capacity;
} Sink;

/* Converts UYVY (8-bit) or P010LE (10-bit 4:2:0, MSB aligned) into v210 in `s->v210`. */
static int to_v210(Sink *s, const OpenMixVideoFrameC *in, size_t *row_bytes) {
    uint32_t w = in->width, h = in->height, x, row;
    size_t words_per_row, need, luma, expected;
    uint16_t *y, *cb, *cr;
    uint32_t *words;
    if (w == 0 || h == 0 || w % 2 != 0 || w > 8192 || h > 8192) return 0;
    *row_bytes = v210_row_bytes(w);
    words_per_row = *row_bytes / 4;
    if (!omx_checked_mul_size(*row_bytes, h, &need)) return 0;
    if (!omx_reserve(&s->v210, &s->v210_capacity, need) ||
        !omx_reserve(&s->line, &s->line_capacity, (size_t)w * 2 * sizeof(uint16_t))) {
        return 0;
    }
    memset(s->v210, 0, need);
    words = (uint32_t *)(void *)s->v210;
    y = (uint16_t *)(void *)s->line;
    cb = y + w;
    cr = y + w + w / 2;
    if (in->pixel_format == PIXEL_UYVY) {
        if (!omx_checked_mul_size((size_t)w * 2, h, &expected) || in->len != expected) return 0;
        for (row = 0; row < h; ++row) {
            const uint8_t *src = in->data + (size_t)row * w * 2;
            for (x = 0; x < w; x += 2) {
                cb[x / 2] = (uint16_t)(src[2 * x] << 2);
                y[x] = (uint16_t)(src[2 * x + 1] << 2);
                cr[x / 2] = (uint16_t)(src[2 * x + 2] << 2);
                y[x + 1] = (uint16_t)(src[2 * x + 3] << 2);
            }
            pack_line(words + row * words_per_row, w, y, cb, cr);
        }
        return 1;
    }
    if (in->pixel_format == PIXEL_P010LE) {
        const uint8_t *chroma;
        if (h % 2 != 0 || !omx_checked_mul_size((size_t)w * 2, h, &luma) ||
            !omx_checked_add_size(luma, luma / 2, &expected) || in->len != expected) {
            return 0;
        }
        chroma = in->data + luma;
        for (row = 0; row < h; ++row) {
            const uint8_t *ys = in->data + (size_t)row * w * 2;
            const uint8_t *uv = chroma + (size_t)(row / 2) * w * 2;
            for (x = 0; x < w; ++x) y[x] = (uint16_t)((ys[2 * x] | (ys[2 * x + 1] << 8)) >> 6);
            /* 4:2:0 -> 4:2:2 by repeating each chroma line. */
            for (x = 0; x < w / 2; ++x) {
                cb[x] = (uint16_t)((uv[4 * x] | (uv[4 * x + 1] << 8)) >> 6);
                cr[x] = (uint16_t)((uv[4 * x + 2] | (uv[4 * x + 3] << 8)) >> 6);
            }
            pack_line(words + row * words_per_row, w, y, cb, cr);
        }
        return 1;
    }
    return 0;
}

static OpenMixPluginInfo info(void) {
    OpenMixPluginInfo result;
    omx_mutex_lock(&g_lock);
    if (!g_loaded) {
        /* Probe just long enough to describe the runtime; a bare query keeps nothing loaded. */
        runtime_load();
        if (g_refs == 0) runtime_unload();
    }
    omx_mutex_unlock(&g_lock);
    result.id = "openmix.sdi.decklink";
    result.display_name = g_runtime.display;
    result.version = "1.4.0";
    result.vendor = "OpenMix reference plugins";
    result.license = "Apache-2.0";
    result.capabilities = CAP_HARDWARE_SDI_SOURCE | CAP_HARDWARE_SDI_SINK | CAP_TALLY;
    result.protocol = PROTOCOL_SDI;
    return result;
}

static void *start(void *host) {
    void *ctx;
    (void)host;
    ctx = calloc(1, 1);
    if (ctx == NULL) return NULL;
    runtime_acquire();
    return ctx;
}

static void stop(void *ctx) {
    if (ctx == NULL) return;
    free(ctx);
    runtime_release();
}

/* Device enumeration requires the vendor interface; without it there is nothing to list. */
static int32_t discover(void *ctx, DiscoveryCallback callback, void *user) {
    (void)ctx;
    (void)callback;
    (void)user;
    return 0;
}

static void *open_source(void *ctx, const char *url, uint32_t latency_ms) {
    (void)ctx;
    (void)url;
    (void)latency_ms;
    return NULL;
}

static int32_t poll_video(void *ctx, OpenMixVideoFrameC *out) {
    (void)ctx;
    (void)out;
    return 0;
}

static int32_t tally(void *ctx, uint8_t program, uint8_t preview) {
    (void)ctx;
    (void)program;
    (void)preview;
    return 0;
}

static void close_source(void *ctx) { (void)ctx; }

static void close_sink(void *ctx) {
    Sink *s = (Sink *)ctx;
    if (s == NULL) return;
    if (s->device) device_close(s->device);
    free(s->v210);
    free(s->line);
    free(s);
}

static void *open_sink(void *ctx, const OpenMixSinkConfigC *config) {
    Sink *s;
    (void)ctx;
    if (config == NULL) return NULL;
    s = (Sink *)calloc(1, sizeof *s);
    if (s == NULL) return NULL;
    s->device = device_open_output(config->target);
    if (s->device == NULL) {
        close_sink(s);
        return NULL;
    }
    return s;
}

static int32_t push_video(void *ctx, const OpenMixVideoFrameC *in) {
    Sink *s = (Sink *)ctx;
    size_t row_bytes = 0;
    if (in->data == NULL || !to_v210(s, in, &row_bytes)) return -1;
    if (device_schedule_v210(s->device, (const uint32_t *)(const void *)s->v210, in->width,
                             in->height, row_bytes) < 0) {
        return -1;
    }
    return 0;
}

OPENMIX_EXPORT const OpenMixPluginVTable *openmix_plugin_v1_entry(void) {
    static const OpenMixPluginVTable table = {
        OPENMIX_PLUGIN_ABI_VERSION, sizeof(OpenMixPluginVTable), info, start, stop,
        discover, open_source, poll_video, NULL, tally, close_source,
        open_sink, push_video, NULL, close_sink};
    return &table;
}
