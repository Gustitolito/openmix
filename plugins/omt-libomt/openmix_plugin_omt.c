/* SPDX-License-Identifier: Apache-2.0
 * OpenMix reference plugin: Open Media Transport through the optional libomt runtime.
 *
 * libomt (MIT) is never linked or bundled. It is loaded at run time from OPENMIX_LIBOMT_PATH,
 * a directory in OPENMIX_LIBOMT_DIR, or the OS loader path. Without it, the plugin loads,
 * reports "runtime not installed" in its display name, discovers nothing and refuses to open
 * streams. Build with OPENMIX_OMT_TEST_STUB=1 to replace libomt by an in-process test pattern
 * that exercises the same mapping code (used by the OpenMix conformance tests).
 */
#include "openmix_dynlib.h"
#include "openmix_plugin_v1.h"

#include <ctype.h>
#include <limits.h>

/* ---- Minimal clean-room binding of the libomt C API subset used below. ----
 * Enumerations travel as C `int`. Verify these declarations against the libomt release you
 * install before relying on them in production. */
#define OMT_FOURCC(a, b, c, d) \
    ((int)((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24)))
enum { OMT_FRAME_METADATA = 1, OMT_FRAME_VIDEO = 2, OMT_FRAME_AUDIO = 4 };
enum { OMT_PREFER_UYVY_OR_BGRA = 1, OMT_QUALITY_DEFAULT = 0, OMT_COLOR_BT709 = 709 };
enum { OMT_FLAG_ALPHA = 2, OMT_FLAG_PREMULTIPLIED = 4 };
#define OMT_CODEC_UYVY OMT_FOURCC('U', 'Y', 'V', 'Y')
#define OMT_CODEC_BGRA OMT_FOURCC('B', 'G', 'R', 'A')
#define OMT_CODEC_NV12 OMT_FOURCC('N', 'V', '1', '2')
#define OMT_CODEC_FPA1 OMT_FOURCC('F', 'P', 'A', '1')

typedef struct omt_tally {
    int preview;
    int program;
} omt_tally;

typedef struct omt_media_frame {
    int type;
    int64_t timestamp;
    int codec;
    int width;
    int height;
    int stride;
    int flags;
    int frame_rate_n;
    int frame_rate_d;
    float aspect_ratio;
    int color_space;
    int sample_rate;
    int channels;
    int samples_per_channel;
    void *data;
    int data_length;
    void *compressed_data;
    int compressed_length;
    void *frame_metadata;
    int frame_metadata_length;
} omt_media_frame;

typedef struct omt_api {
    char **(*discovery_getaddresses)(int *count);
    void *(*receive_create)(const char *address, int frame_types, int preferred, int flags);
    void (*receive_destroy)(void *receiver);
    omt_media_frame *(*receive)(void *receiver, int frame_types, int timeout_ms);
    void (*receive_settally)(void *receiver, omt_tally *tally);
    void *(*send_create)(const char *name, int quality);
    int (*send)(void *sender, omt_media_frame *frame);
    void (*send_destroy)(void *sender);
} omt_api;

#define MAX_AUDIO_SAMPLES (48000u * 2u)
#define STUB_ADDRESS "OPENMIX-STUB (Test Pattern)"

static struct {
    omx_lib lib;
    omt_api api;
    int ready;
    char status[192];
    char display[256];
} g_runtime;

/* g_lock guards g_runtime, g_loaded and g_refs. The runtime is resident while at least one
 * init() context is alive and is unloaded by the last shutdown(). */
static omx_mutex g_lock = OMX_MUTEX_INIT;
static unsigned g_refs;
static int g_loaded;

#if defined(OPENMIX_OMT_TEST_STUB)
/* ---- In-process stand-in for libomt: a padded 2x2 BGRA pattern and planar audio. ----
 * Extra addresses replay the same pattern with one malformed field, so the conformance tests
 * can prove that hostile frame descriptors are rejected instead of being read. */
enum {
    STUB_OK,
    STUB_NEG_STRIDE,
    STUB_NEG_LENGTH,
    STUB_HUGE_SIZE,
    STUB_SHORT_LENGTH,
    STUB_NEG_AUDIO_STRIDE,
    STUB_HUGE_AUDIO,
    STUB_UNALIGNED_AUDIO,
    STUB_BIG_STRIDE,
    STUB_ODD_AUDIO_STRIDE,
    STUB_MODES
};

static const char *const stub_modes[STUB_MODES] = {
    STUB_ADDRESS,
    "OPENMIX-STUB-NEG-STRIDE",
    "OPENMIX-STUB-NEG-LENGTH",
    "OPENMIX-STUB-HUGE-SIZE",
    "OPENMIX-STUB-SHORT-LENGTH",
    "OPENMIX-STUB-NEG-AUDIO-STRIDE",
    "OPENMIX-STUB-HUGE-AUDIO",
    "OPENMIX-STUB-UNALIGNED-AUDIO",
    "OPENMIX-STUB-BIG-STRIDE",
    "OPENMIX-STUB-ODD-AUDIO-STRIDE"};

typedef struct StubReceiver {
    unsigned tick;
    int mode;
    omt_tally tally;
    omt_media_frame frame;
    uint8_t pixels[2 * 12];
    float planes[2 * 4];
    uint8_t unaligned[1 + 2 * 4 * sizeof(float)];
} StubReceiver;

static char *stub_addresses[] = {(char *)STUB_ADDRESS};

static char **stub_discovery(int *count) {
    *count = 1;
    return stub_addresses;
}

static void *stub_receive_create(const char *address, int types, int preferred, int flags) {
    int mode;
    StubReceiver *s;
    (void)types;
    (void)preferred;
    (void)flags;
    for (mode = 0; mode < STUB_MODES; ++mode) {
        if (strcmp(address, stub_modes[mode]) == 0) break;
    }
    if (mode == STUB_MODES) return NULL;
    s = (StubReceiver *)calloc(1, sizeof *s);
    if (s != NULL) s->mode = mode;
    return s;
}

static void stub_receive_destroy(void *receiver) { free(receiver); }

static omt_media_frame *stub_receive(void *receiver, int types, int timeout_ms) {
    static const uint8_t alpha[4] = {0, 128, 255, 64};
    StubReceiver *s = (StubReceiver *)receiver;
    int i;
    (void)timeout_ms;
    memset(&s->frame, 0, sizeof s->frame);
    if ((s->tick++ & 1u) == 0 && (types & OMT_FRAME_AUDIO)) {
        for (i = 0; i < 4; ++i) {
            s->planes[i] = 0.5f - 0.25f * (float)i;
            s->planes[4 + i] = -s->planes[i];
        }
        s->frame.type = OMT_FRAME_AUDIO;
        s->frame.codec = OMT_CODEC_FPA1;
        s->frame.sample_rate = 48000;
        s->frame.channels = 2;
        s->frame.samples_per_channel = 4;
        s->frame.stride = 4 * (int)sizeof(float);
        s->frame.data = s->planes;
        s->frame.data_length = (int)sizeof s->planes;
        if (s->mode == STUB_NEG_AUDIO_STRIDE) s->frame.stride = -16;
        if (s->mode == STUB_ODD_AUDIO_STRIDE) s->frame.stride = 4 * (int)sizeof(float) + 2;
        if (s->mode == STUB_HUGE_AUDIO) {
            s->frame.samples_per_channel = INT_MAX;
            s->frame.stride = INT_MAX;
        }
        if (s->mode == STUB_UNALIGNED_AUDIO) {
            memcpy(s->unaligned + 1, s->planes, sizeof s->planes);
            s->frame.data = s->unaligned + 1;
        }
        return &s->frame;
    }
    for (i = 0; i < 4; ++i) {
        uint8_t *px = s->pixels + (i / 2) * 12 + (i % 2) * 4;
        px[0] = s->tally.program ? 255 : 0;
        px[1] = s->tally.preview ? 255 : 0;
        px[2] = 32;
        px[3] = alpha[i];
    }
    s->frame.type = OMT_FRAME_VIDEO;
    s->frame.codec = OMT_CODEC_BGRA;
    s->frame.width = 2;
    s->frame.height = 2;
    s->frame.stride = 12;
    s->frame.flags = OMT_FLAG_ALPHA;
    s->frame.data = s->pixels;
    s->frame.data_length = (int)sizeof s->pixels;
    if (s->mode == STUB_NEG_STRIDE) s->frame.stride = -12;
    if (s->mode == STUB_NEG_LENGTH) s->frame.data_length = -1;
    if (s->mode == STUB_BIG_STRIDE) {
        s->frame.stride = 0x10000000;
        s->frame.data_length = INT_MAX;
    }
    if (s->mode == STUB_SHORT_LENGTH) s->frame.data_length = 19; /* needs 12 + 8 */
    if (s->mode == STUB_HUGE_SIZE) {
        s->frame.width = 100000;
        s->frame.stride = INT_MAX;
        s->frame.data_length = INT_MAX;
    }
    return &s->frame;
}

static void stub_settally(void *receiver, omt_tally *tally) {
    ((StubReceiver *)receiver)->tally = *tally;
}

static void *stub_send_create(const char *name, int quality) {
    (void)quality;
    return name && name[0] ? calloc(1, 1) : NULL;
}

static int stub_send(void *sender, omt_media_frame *frame) {
    (void)sender;
    return frame && frame->data && frame->data_length > 0 ? frame->data_length : -1;
}

static void stub_send_destroy(void *sender) { free(sender); }

static void probe(void) {
    omt_api api = {stub_discovery, stub_receive_create, stub_receive_destroy, stub_receive,
                   stub_settally, stub_send_create, stub_send, stub_send_destroy};
    g_runtime.api = api;
    g_runtime.ready = 1;
    omx_copy(g_runtime.status, sizeof g_runtime.status, "test stub");
}
#else
static void probe(void) {
    static const char *const names[] = {
#if defined(_WIN32)
        "libomt.dll",
#elif defined(__APPLE__)
        "libomt.dylib",
#else
        "libomt.so",
#endif
        NULL};
    static const char *const dirs[] = {"OPENMIX_LIBOMT_DIR", NULL};
    omx_lib lib = omx_lib_find("OPENMIX_LIBOMT_PATH", dirs, names, g_runtime.status,
                               sizeof g_runtime.status);
    omt_api *a = &g_runtime.api;
    if (lib == NULL) return;
    if (!OMX_SYM(lib, "omt_discovery_getaddresses", a->discovery_getaddresses) ||
        !OMX_SYM(lib, "omt_receive_create", a->receive_create) ||
        !OMX_SYM(lib, "omt_receive_destroy", a->receive_destroy) ||
        !OMX_SYM(lib, "omt_receive", a->receive) ||
        !OMX_SYM(lib, "omt_receive_settally", a->receive_settally) ||
        !OMX_SYM(lib, "omt_send_create", a->send_create) ||
        !OMX_SYM(lib, "omt_send", a->send) ||
        !OMX_SYM(lib, "omt_send_destroy", a->send_destroy)) {
        omx_copy(g_runtime.status, sizeof g_runtime.status, "libomt is missing required exports");
        omx_lib_close(lib);
        memset(a, 0, sizeof *a);
        return;
    }
    /* Kept resident until the last shutdown() calls runtime_unload(). */
    g_runtime.lib = lib;
    g_runtime.ready = 1;
    omx_copy(g_runtime.status, sizeof g_runtime.status, "libomt loaded");
}
#endif

/* Callers hold g_lock. */
static void runtime_load(void) {
    if (g_loaded) return;
    probe();
    g_loaded = 1;
    /* The display name is published once: hosts keep the pointer for the plugin's lifetime. */
    if (g_runtime.display[0] == '\0') {
        snprintf(g_runtime.display, sizeof g_runtime.display, "OMT via libomt (%s)",
                 g_runtime.status);
    }
}

/* Callers hold g_lock. Closes the vendor runtime and forgets every resolved entry point. */
static void runtime_unload(void) {
    omx_lib_close(g_runtime.lib);
    g_runtime.lib = NULL;
    memset(&g_runtime.api, 0, sizeof g_runtime.api);
    g_runtime.ready = 0;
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

static OpenMixPluginInfo info(void) {
    OpenMixPluginInfo result;
    omx_mutex_lock(&g_lock);
    if (!g_loaded) {
        /* Probe just long enough to describe the runtime; a bare query keeps nothing loaded. */
        runtime_load();
        if (g_refs == 0) runtime_unload();
    }
    omx_mutex_unlock(&g_lock);
    result.id = "openmix.omt.libomt";
    result.display_name = g_runtime.display;
    result.version = "1.4.0";
    result.vendor = "OpenMix reference plugins";
    result.license = "Apache-2.0";
    result.capabilities = CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY;
    result.protocol = PROTOCOL_OMT;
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

static int32_t discover(void *ctx, DiscoveryCallback callback, void *user) {
    char url[1024];
    char encoded[960];
    char **addresses;
    int count = 0;
    int i;
    (void)ctx;
    if (!g_runtime.ready) return 0;
    addresses = g_runtime.api.discovery_getaddresses(&count);
    for (i = 0; addresses != NULL && i < count; ++i) {
        if (addresses[i] == NULL) continue;
        omx_percent_encode(encoded, sizeof encoded, addresses[i]);
        snprintf(url, sizeof url, "libomt:%s", encoded);
        callback(addresses[i], url, user);
    }
    return 0;
}

typedef struct Source {
    void *receiver;
    uint8_t *video;
    size_t video_capacity;
    float *pending;
    size_t pending_len;
    float *audio;
    size_t audio_len;
} Source;

/* Maps "libomt:<encoded address>" or "omt://host:port[/name]" to a libomt address. */
static int address_from_url(const char *url, char *address, size_t size) {
    const char *end;
    if (strncmp(url, "libomt:", 7) == 0) return omx_percent_decode(address, size, url + 7);
    if (strncmp(url, "omt://", 6) != 0) return 0;
    end = strpbrk(url + 6, "/?");
    if (end == NULL) end = url + strlen(url);
    if ((size_t)(end - url) >= size) return 0;
    memcpy(address, url, (size_t)(end - url));
    address[end - url] = '\0';
    return 1;
}

static void close_source(void *ctx) {
    Source *s = (Source *)ctx;
    if (s == NULL) return;
    if (s->receiver) g_runtime.api.receive_destroy(s->receiver);
    free(s->video);
    free(s->pending);
    free(s->audio);
    free(s);
}

static void *open_source(void *ctx, const char *url, uint32_t latency_ms) {
    char address[1024];
    Source *s;
    (void)ctx;
    (void)latency_ms;
    if (!g_runtime.ready || url == NULL || !address_from_url(url, address, sizeof address)) {
        return NULL;
    }
    s = (Source *)calloc(1, sizeof *s);
    if (s == NULL) return NULL;
    s->pending = (float *)calloc(MAX_AUDIO_SAMPLES, sizeof(float));
    s->audio = (float *)calloc(MAX_AUDIO_SAMPLES, sizeof(float));
    if (s->pending && s->audio) {
        s->receiver = g_runtime.api.receive_create(
            address, OMT_FRAME_VIDEO | OMT_FRAME_AUDIO | OMT_FRAME_METADATA,
            OMT_PREFER_UYVY_OR_BGRA, 0);
    }
    if (s->receiver == NULL) {
        close_source(s);
        return NULL;
    }
    return s;
}

/* Interleaves the first two planar channels (mono is duplicated) into the pending queue.
 * Every size comes from signed runtime fields, so each one is range checked before use and the
 * samples are read with memcpy because the runtime gives no alignment guarantee. */
static void queue_audio(Source *s, const omt_media_frame *f) {
    size_t frames, plane, second, floats, bytes, i;
    if (f->codec != OMT_CODEC_FPA1 || f->sample_rate != 48000 || f->channels <= 0 ||
        f->samples_per_channel <= 0 || f->stride <= 0 || f->data_length <= 0 ||
        f->data == NULL) {
        return;
    }
    frames = (size_t)f->samples_per_channel;
    if (frames > MAX_AUDIO_SAMPLES / 2) return;
    if (f->stride % (int)sizeof(float) != 0) return;
    plane = (size_t)f->stride / sizeof(float);
    if (plane < frames) return;
    second = f->channels > 1 ? plane : 0;
    if (!omx_checked_add_size(second, frames, &floats) ||
        !omx_checked_mul_size(floats, sizeof(float), &bytes) || (size_t)f->data_length < bytes) {
        return;
    }
    if (s->pending_len + frames * 2 > MAX_AUDIO_SAMPLES) s->pending_len = 0;
    for (i = 0; i < frames; ++i) {
        s->pending[s->pending_len++] = omx_load_f32(f->data, i);
        s->pending[s->pending_len++] = omx_load_f32(f->data, second + i);
    }
}

static int32_t copy_video(Source *s, const omt_media_frame *f, OpenMixVideoFrameC *out) {
    size_t row, tight, span, i, bytes_per_pixel;
    uint32_t format;
    if (f->data == NULL || f->data_length <= 0 || f->width <= 0) return 0;
    if (f->codec == OMT_CODEC_BGRA) {
        format = PIXEL_BGRA8;
        bytes_per_pixel = 4;
    } else if (f->codec == OMT_CODEC_UYVY && f->width % 2 == 0) {
        format = PIXEL_UYVY;
        bytes_per_pixel = 2;
    } else {
        return 0;
    }
    /* Reject non-positive, oversized or overflowing geometry, and any frame whose buffer does
     * not cover every row that is read. */
    if (!omx_check_image(f->width, f->height, f->stride, bytes_per_pixel,
                         OMX_MAX_RECV_FRAME_BYTES, &row, &tight, &span) ||
        (size_t)f->data_length < span) {
        return 0;
    }
    if (!omx_reserve(&s->video, &s->video_capacity, tight)) return -1;
    omx_pack_rows(s->video, (const uint8_t *)f->data, row, (size_t)f->stride, (size_t)f->height);
    if (format == PIXEL_BGRA8) {
        for (i = 0; i < tight; i += 4) {
            uint8_t *px = s->video + i;
            if (!(f->flags & OMT_FLAG_ALPHA)) {
                px[3] = 255;
            } else if ((f->flags & OMT_FLAG_PREMULTIPLIED) && px[3] != 0 && px[3] != 255) {
                /* OpenMix expects straight alpha for BGRA8. */
                int c;
                for (c = 0; c < 3; ++c) {
                    unsigned v = (unsigned)px[c] * 255u / px[3];
                    px[c] = (uint8_t)(v > 255u ? 255u : v);
                }
            }
        }
    }
    out->data = s->video;
    out->len = tight;
    out->width = (uint32_t)f->width;
    out->height = (uint32_t)f->height;
    out->pixel_format = format;
    out->pts_ns = omx_ticks_to_ns(f->timestamp);
    return 1;
}

static int32_t poll_video(void *ctx, OpenMixVideoFrameC *out) {
    Source *s = (Source *)ctx;
    int budget;
    for (budget = 0; budget < 16; ++budget) {
        omt_media_frame *f =
            g_runtime.api.receive(s->receiver, OMT_FRAME_VIDEO | OMT_FRAME_AUDIO, 0);
        if (f == NULL) return 0;
        if (f->type == OMT_FRAME_AUDIO) {
            queue_audio(s, f);
        } else if (f->type == OMT_FRAME_VIDEO) {
            int32_t rc = copy_video(s, f, out);
            if (rc != 0) return rc;
        }
    }
    return 0;
}

static int32_t poll_audio(void *ctx, OpenMixAudioFrameC *out) {
    Source *s = (Source *)ctx;
    if (s->pending_len == 0) return 0;
    memcpy(s->audio, s->pending, s->pending_len * sizeof(float));
    s->audio_len = s->pending_len;
    s->pending_len = 0;
    out->samples = s->audio;
    out->sample_count = s->audio_len;
    out->sample_rate = 48000;
    out->channels = 2;
    out->start_sample_offset = 0;
    return 1;
}

static int32_t tally(void *ctx, uint8_t program, uint8_t preview) {
    Source *s = (Source *)ctx;
    omt_tally t;
    t.program = program ? 1 : 0;
    t.preview = preview ? 1 : 0;
    g_runtime.api.receive_settally(s->receiver, &t);
    return 0;
}

typedef struct Sink {
    void *sender;
    uint8_t *video;
    size_t video_capacity;
    uint8_t *audio;
    size_t audio_capacity;
} Sink;

static void close_sink(void *ctx) {
    Sink *s = (Sink *)ctx;
    if (s == NULL) return;
    if (s->sender) g_runtime.api.send_destroy(s->sender);
    free(s->video);
    free(s->audio);
    free(s);
}

/* True for "omt://..." with optional leading blanks, in any letter case. */
static int is_omt_url(const char *target) {
    static const char scheme[] = "omt://";
    size_t i;
    for (;;) {
        if (isspace((unsigned char)*target)) ++target;
        else if ((unsigned char)target[0] == 0xC2 && (unsigned char)target[1] == 0xA0) target += 2;
        else break;
    }
    for (i = 0; i < sizeof scheme - 1; ++i) {
        char c = target[i];
        if (c >= 'A' && c <= 'Z') c = (char)(c - 'A' + 'a');
        if (c != scheme[i]) return 0;
    }
    return 1;
}

static void *open_sink(void *ctx, const OpenMixSinkConfigC *config) {
    Sink *s;
    (void)ctx;
    if (!g_runtime.ready || config == NULL || config->target == NULL || !config->target[0]) {
        return NULL;
    }
    /* send_create() takes only a stream name, so it cannot honor the bind address and port of
     * an "omt://ip:port/name" target. Declining lets the host fall back to the built-in OMT
     * transport, which binds exactly where the target says (for example loopback only). */
    if (is_omt_url(config->target)) return NULL;
    s = (Sink *)calloc(1, sizeof *s);
    if (s == NULL) return NULL;
    /* libomt copies the name during creation. */
    s->sender = g_runtime.api.send_create(config->target, OMT_QUALITY_DEFAULT);
    if (s->sender == NULL) {
        close_sink(s);
        return NULL;
    }
    return s;
}

static int32_t push_video(void *ctx, const OpenMixVideoFrameC *in) {
    Sink *s = (Sink *)ctx;
    omt_media_frame f;
    size_t row, rows, expected, i;
    memset(&f, 0, sizeof f);
    if (in->data == NULL || in->width == 0 || in->height == 0 || in->width > OMX_MAX_DIMENSION ||
        in->height > OMX_MAX_DIMENSION || in->len > OMX_MAX_SEND_FRAME_BYTES) {
        return -1;
    }
    rows = in->height;
    switch (in->pixel_format) {
    case PIXEL_BGRA8:
    case PIXEL_RGBA8:
        f.codec = OMT_CODEC_BGRA;
        f.flags = OMT_FLAG_ALPHA;
        row = (size_t)in->width * 4;
        break;
    case PIXEL_UYVY:
        if (in->width % 2 != 0) return -1;
        f.codec = OMT_CODEC_UYVY;
        row = (size_t)in->width * 2;
        break;
    case PIXEL_NV12:
        if (in->width % 2 != 0 || in->height % 2 != 0) return -1;
        f.codec = OMT_CODEC_NV12;
        row = in->width;
        rows = (size_t)in->height + in->height / 2;
        break;
    default:
        return -1;
    }
    if (!omx_checked_mul_size(row, rows, &expected) || in->len != expected ||
        !omx_reserve(&s->video, &s->video_capacity, in->len)) {
        return -1;
    }
    memcpy(s->video, in->data, in->len);
    if (in->pixel_format == PIXEL_RGBA8) {
        for (i = 0; i + 4 <= in->len; i += 4) {
            uint8_t r = s->video[i];
            s->video[i] = s->video[i + 2];
            s->video[i + 2] = r;
        }
    }
    f.type = OMT_FRAME_VIDEO;
    f.timestamp = (int64_t)(in->pts_ns / 100u);
    f.width = (int)in->width;
    f.height = (int)in->height;
    f.stride = (int)row;
    f.frame_rate_n = 60;
    f.frame_rate_d = 1;
    f.aspect_ratio = (float)in->width / (float)in->height;
    f.color_space = OMT_COLOR_BT709;
    f.data = s->video;
    f.data_length = (int)in->len;
    return g_runtime.api.send(s->sender, &f) < 0 ? -1 : 0;
}

static int32_t push_audio(void *ctx, const OpenMixAudioFrameC *in) {
    Sink *s = (Sink *)ctx;
    omt_media_frame f;
    size_t frames, i;
    float *planes;
    uint64_t seconds, rest;
    if (in->samples == NULL || in->channels != 2 || in->sample_count == 0 ||
        in->sample_count % 2 != 0 || in->sample_count > MAX_AUDIO_SAMPLES ||
        in->sample_rate == 0 || in->sample_rate > OMX_MAX_SAMPLE_RATE) {
        return -1;
    }
    frames = in->sample_count / 2;
    if (!omx_reserve(&s->audio, &s->audio_capacity, in->sample_count * sizeof(float))) return -1;
    planes = (float *)(void *)s->audio;
    for (i = 0; i < frames; ++i) {
        planes[i] = in->samples[2 * i];
        planes[frames + i] = in->samples[2 * i + 1];
    }
    memset(&f, 0, sizeof f);
    f.type = OMT_FRAME_AUDIO;
    f.codec = OMT_CODEC_FPA1;
    /* 100 ns ticks, split so a long-running offset cannot overflow 64 bits. */
    seconds = in->start_sample_offset / in->sample_rate;
    rest = in->start_sample_offset % in->sample_rate;
    f.timestamp = seconds > (uint64_t)INT64_MAX / 10000000u - 1u
                      ? INT64_MAX
                      : (int64_t)(seconds * 10000000u + rest * 10000000u / in->sample_rate);
    f.sample_rate = (int)in->sample_rate;
    f.channels = 2;
    f.samples_per_channel = (int)frames;
    f.stride = (int)(frames * sizeof(float));
    f.data = planes;
    f.data_length = (int)(in->sample_count * sizeof(float));
    return g_runtime.api.send(s->sender, &f) < 0 ? -1 : 0;
}

OPENMIX_EXPORT const OpenMixPluginVTable *openmix_plugin_v1_entry(void) {
    static const OpenMixPluginVTable table = {
        OPENMIX_PLUGIN_ABI_VERSION, sizeof(OpenMixPluginVTable), info, start, stop,
        discover, open_source, poll_video, poll_audio, tally, close_source,
        open_sink, push_video, push_audio, close_sink};
    return &table;
}
