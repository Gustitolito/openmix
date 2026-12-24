/* SPDX-License-Identifier: Apache-2.0
 * OpenMix reference plugin: bridge to an NDI runtime installed by the user.
 *
 * No NDI SDK header, library or binary is part of OpenMix. The runtime is loaded at run time
 * from OPENMIX_NDI_LIBRARY, NDI_RUNTIME_DIR_V6, NDI_RUNTIME_DIR_V5 or the OS loader path. The
 * declarations below are minimal, independently written C typedefs for the runtime entry
 * points this adapter calls. Obtain the runtime and any redistribution rights from its vendor.
 * Without a runtime the plugin loads, reports "runtime not installed", discovers nothing and
 * refuses to open streams. Build with OPENMIX_NDI_TEST_STUB=1 to replace the runtime by an
 * in-process test pattern that exercises the same mapping code (used by the conformance tests).
 */
#include "openmix_dynlib.h"
#include "openmix_plugin_v1.h"

#include <limits.h>

/* ---- Minimal runtime binding. `bool` fields and returns are one byte. ---- */
#define NDI_FOURCC(a, b, c, d) \
    ((int)((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24)))
#define NDI_UYVY NDI_FOURCC('U', 'Y', 'V', 'Y')
#define NDI_BGRA NDI_FOURCC('B', 'G', 'R', 'A')
#define NDI_BGRX NDI_FOURCC('B', 'G', 'R', 'X')
#define NDI_RGBA NDI_FOURCC('R', 'G', 'B', 'A')
#define NDI_RGBX NDI_FOURCC('R', 'G', 'B', 'X')
#define NDI_NV12 NDI_FOURCC('N', 'V', '1', '2')
#define NDI_FLTP NDI_FOURCC('F', 'L', 'T', 'p')
enum { NDI_FRAME_VIDEO = 1, NDI_FRAME_AUDIO = 2 };
enum { NDI_COLOR_UYVY_BGRA = 1, NDI_BANDWIDTH_HIGHEST = 100, NDI_PROGRESSIVE = 1 };
#define NDI_TIMECODE_SYNTHESIZE INT64_MAX

typedef struct ndi_source {
    const char *name;
    const char *url;
} ndi_source;

typedef struct ndi_find_settings {
    uint8_t show_local_sources;
    const char *groups;
    const char *extra_ips;
} ndi_find_settings;

typedef struct ndi_recv_settings {
    ndi_source source;
    int color_format;
    int bandwidth;
    uint8_t allow_fields;
    const char *receiver_name;
} ndi_recv_settings;

typedef struct ndi_video_frame {
    int width;
    int height;
    int fourcc;
    int frame_rate_n;
    int frame_rate_d;
    float aspect_ratio;
    int frame_format;
    int64_t timecode;
    uint8_t *data;
    int line_stride;
    const char *metadata;
    int64_t timestamp;
} ndi_video_frame;

typedef struct ndi_audio_frame {
    int sample_rate;
    int channels;
    int samples;
    int64_t timecode;
    int fourcc;
    uint8_t *data;
    int channel_stride;
    const char *metadata;
    int64_t timestamp;
} ndi_audio_frame;

typedef struct ndi_tally {
    uint8_t on_program;
    uint8_t on_preview;
} ndi_tally;

typedef struct ndi_send_settings {
    const char *name;
    const char *groups;
    uint8_t clock_video;
    uint8_t clock_audio;
} ndi_send_settings;

typedef struct ndi_api {
    uint8_t (*initialize)(void);
    void (*destroy)(void);
    void *(*find_create)(const ndi_find_settings *settings);
    void (*find_destroy)(void *finder);
    uint8_t (*find_wait)(void *finder, uint32_t timeout_ms);
    const ndi_source *(*find_sources)(void *finder, uint32_t *count);
    void *(*recv_create)(const ndi_recv_settings *settings);
    void (*recv_destroy)(void *receiver);
    int (*recv_capture)(void *receiver, ndi_video_frame *video, ndi_audio_frame *audio,
                        void *metadata, uint32_t timeout_ms);
    void (*recv_free_video)(void *receiver, const ndi_video_frame *video);
    void (*recv_free_audio)(void *receiver, const ndi_audio_frame *audio);
    uint8_t (*recv_set_tally)(void *receiver, const ndi_tally *tally);
    void *(*send_create)(const ndi_send_settings *settings);
    void (*send_destroy)(void *sender);
    void (*send_video)(void *sender, const ndi_video_frame *video);
    void (*send_audio)(void *sender, const ndi_audio_frame *audio);
} ndi_api;

#define MAX_AUDIO_SAMPLES (48000u * 2u)

static struct {
    omx_lib lib;
    ndi_api api;
    int ready;
    char status[192];
    char display[256];
} g_runtime;

/* g_lock guards g_runtime, g_loaded and g_refs; the runtime is resident while at least one
 * init() context is alive. g_finder_lock serializes use of every NDI finder. */
static omx_mutex g_lock = OMX_MUTEX_INIT;
static omx_mutex g_finder_lock = OMX_MUTEX_INIT;
static unsigned g_refs;
static int g_loaded;

#if defined(OPENMIX_NDI_TEST_STUB)
/* ---- In-process stand-in for the runtime: a padded 2x2 BGRA pattern and planar audio.
 * Extra source names replay it with one malformed field so the conformance tests can prove that
 * hostile frame descriptors are rejected instead of being read. ---- */
enum {
    STUB_OK,
    STUB_NEG_STRIDE,
    STUB_HUGE_SIZE,
    STUB_NEG_AUDIO_STRIDE,
    STUB_HUGE_AUDIO,
    STUB_UNALIGNED_AUDIO,
    STUB_BIG_STRIDE,
    STUB_ODD_AUDIO_STRIDE,
    STUB_MODES
};

static const char *const stub_modes[STUB_MODES] = {
    "OPENMIX-NDI-STUB",
    "OPENMIX-NDI-STUB-NEG-STRIDE",
    "OPENMIX-NDI-STUB-HUGE-SIZE",
    "OPENMIX-NDI-STUB-NEG-AUDIO-STRIDE",
    "OPENMIX-NDI-STUB-HUGE-AUDIO",
    "OPENMIX-NDI-STUB-UNALIGNED-AUDIO",
    "OPENMIX-NDI-STUB-BIG-STRIDE",
    "OPENMIX-NDI-STUB-ODD-AUDIO-STRIDE"};

typedef struct StubReceiver {
    unsigned tick;
    int mode;
    uint8_t pixels[2 * 12];
    float planes[2 * 4];
    uint8_t unaligned[1 + 2 * 4 * sizeof(float)];
} StubReceiver;

static ndi_source g_stub_source = {"OPENMIX-NDI-STUB", "127.0.0.1:0"};

static uint8_t stub_initialize(void) { return 1; }
static void stub_destroy(void) {}
static void *stub_find_create(const ndi_find_settings *settings) {
    (void)settings;
    return calloc(1, 1);
}
static void stub_find_destroy(void *finder) { free(finder); }
static uint8_t stub_find_wait(void *finder, uint32_t timeout_ms) {
    (void)finder;
    (void)timeout_ms;
    return 1;
}
static const ndi_source *stub_find_sources(void *finder, uint32_t *count) {
    (void)finder;
    *count = 1;
    return &g_stub_source;
}

static void *stub_recv_create(const ndi_recv_settings *settings) {
    int mode;
    StubReceiver *r;
    if (settings->source.name == NULL) return NULL;
    for (mode = 0; mode < STUB_MODES; ++mode) {
        if (strcmp(settings->source.name, stub_modes[mode]) == 0) break;
    }
    if (mode == STUB_MODES) return NULL;
    r = (StubReceiver *)calloc(1, sizeof *r);
    if (r != NULL) r->mode = mode;
    return r;
}

static void stub_recv_destroy(void *receiver) { free(receiver); }

static int stub_recv_capture(void *receiver, ndi_video_frame *video, ndi_audio_frame *audio,
                             void *metadata, uint32_t timeout_ms) {
    static const uint8_t alpha[4] = {0, 128, 255, 64};
    StubReceiver *r = (StubReceiver *)receiver;
    int i;
    (void)metadata;
    (void)timeout_ms;
    if ((r->tick++ & 1u) == 0) {
        for (i = 0; i < 4; ++i) {
            r->planes[i] = 0.5f - 0.25f * (float)i;
            r->planes[4 + i] = -r->planes[i];
        }
        audio->sample_rate = 48000;
        audio->channels = 2;
        audio->samples = 4;
        audio->fourcc = NDI_FLTP;
        audio->data = (uint8_t *)r->planes;
        audio->channel_stride = 4 * (int)sizeof(float);
        if (r->mode == STUB_NEG_AUDIO_STRIDE) audio->channel_stride = -16;
        if (r->mode == STUB_ODD_AUDIO_STRIDE) {
            audio->channel_stride = 4 * (int)sizeof(float) + 2;
        }
        if (r->mode == STUB_HUGE_AUDIO) {
            audio->samples = INT_MAX;
            audio->channel_stride = INT_MAX;
        }
        if (r->mode == STUB_UNALIGNED_AUDIO) {
            memcpy(r->unaligned + 1, r->planes, sizeof r->planes);
            audio->data = r->unaligned + 1;
        }
        return NDI_FRAME_AUDIO;
    }
    for (i = 0; i < 4; ++i) {
        uint8_t *px = r->pixels + (i / 2) * 12 + (i % 2) * 4;
        px[0] = 1;
        px[1] = 2;
        px[2] = 3;
        px[3] = alpha[i];
    }
    video->width = 2;
    video->height = 2;
    video->fourcc = NDI_BGRA;
    video->data = r->pixels;
    video->line_stride = 12;
    if (r->mode == STUB_NEG_STRIDE) video->line_stride = -12;
    if (r->mode == STUB_BIG_STRIDE) video->line_stride = 0x10000000;
    if (r->mode == STUB_HUGE_SIZE) {
        video->width = 100000;
        video->line_stride = INT_MAX;
    }
    return NDI_FRAME_VIDEO;
}

static void stub_recv_free_video(void *receiver, const ndi_video_frame *video) {
    (void)receiver;
    (void)video;
}
static void stub_recv_free_audio(void *receiver, const ndi_audio_frame *audio) {
    (void)receiver;
    (void)audio;
}
static uint8_t stub_recv_set_tally(void *receiver, const ndi_tally *tally) {
    (void)receiver;
    (void)tally;
    return 1;
}
static void *stub_send_create(const ndi_send_settings *settings) {
    return settings->name && settings->name[0] ? calloc(1, 1) : NULL;
}
static void stub_send_destroy(void *sender) { free(sender); }
static void stub_send_video(void *sender, const ndi_video_frame *video) {
    (void)sender;
    (void)video;
}
static void stub_send_audio(void *sender, const ndi_audio_frame *audio) {
    (void)sender;
    (void)audio;
}

static void probe(void) {
    ndi_api api = {stub_initialize,     stub_destroy,        stub_find_create,
                   stub_find_destroy,   stub_find_wait,      stub_find_sources,
                   stub_recv_create,    stub_recv_destroy,   stub_recv_capture,
                   stub_recv_free_video, stub_recv_free_audio, stub_recv_set_tally,
                   stub_send_create,    stub_send_destroy,   stub_send_video,
                   stub_send_audio};
    g_runtime.api = api;
    g_runtime.ready = 1;
    omx_copy(g_runtime.status, sizeof g_runtime.status, "test stub");
}
#else
static void probe(void) {
    static const char *const names[] = {
#if defined(_WIN32)
#if defined(_WIN64)
        "Processing.NDI.Lib.x64.dll",
#else
        "Processing.NDI.Lib.x86.dll",
#endif
#elif defined(__APPLE__)
        "libndi.dylib",
#else
        "libndi.so.6", "libndi.so.5", "libndi.so",
#endif
        NULL};
    static const char *const dirs[] = {"NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5", NULL};
    omx_lib lib = omx_lib_find("OPENMIX_NDI_LIBRARY", dirs, names, g_runtime.status,
                               sizeof g_runtime.status);
    ndi_api *a = &g_runtime.api;
    if (lib == NULL) return;
    if (!OMX_SYM(lib, "NDIlib_initialize", a->initialize) ||
        !OMX_SYM(lib, "NDIlib_find_create_v2", a->find_create) ||
        !OMX_SYM(lib, "NDIlib_find_destroy", a->find_destroy) ||
        !OMX_SYM(lib, "NDIlib_find_wait_for_sources", a->find_wait) ||
        !OMX_SYM(lib, "NDIlib_find_get_current_sources", a->find_sources) ||
        !OMX_SYM(lib, "NDIlib_recv_create_v3", a->recv_create) ||
        !OMX_SYM(lib, "NDIlib_recv_destroy", a->recv_destroy) ||
        !OMX_SYM(lib, "NDIlib_recv_capture_v3", a->recv_capture) ||
        !OMX_SYM(lib, "NDIlib_recv_free_video_v2", a->recv_free_video) ||
        !OMX_SYM(lib, "NDIlib_recv_free_audio_v3", a->recv_free_audio) ||
        !OMX_SYM(lib, "NDIlib_recv_set_tally", a->recv_set_tally) ||
        !OMX_SYM(lib, "NDIlib_send_create", a->send_create) ||
        !OMX_SYM(lib, "NDIlib_send_destroy", a->send_destroy) ||
        !OMX_SYM(lib, "NDIlib_send_send_video_v2", a->send_video) ||
        !OMX_SYM(lib, "NDIlib_send_send_audio_v3", a->send_audio)) {
        omx_copy(g_runtime.status, sizeof g_runtime.status,
                 "NDI runtime is missing required exports");
        omx_lib_close(lib);
        memset(a, 0, sizeof *a);
        return;
    }
    /* Optional: not every runtime build exports a destructor. */
    if (!OMX_SYM(lib, "NDIlib_destroy", a->destroy)) a->destroy = NULL;
    if (!a->initialize()) {
        omx_copy(g_runtime.status, sizeof g_runtime.status, "NDI runtime refused this CPU");
        omx_lib_close(lib);
        memset(a, 0, sizeof *a);
        return;
    }
    /* Kept resident until the last shutdown() calls runtime_unload(). */
    g_runtime.lib = lib;
    g_runtime.ready = 1;
    omx_copy(g_runtime.status, sizeof g_runtime.status, "NDI runtime loaded");
}
#endif

/* Callers hold g_lock. */
static void runtime_load(void) {
    if (g_loaded) return;
    probe();
    g_loaded = 1;
    /* The display name is published once: hosts keep the pointer for the plugin's lifetime. */
    if (g_runtime.display[0] == '\0') {
        snprintf(g_runtime.display, sizeof g_runtime.display, "NDI bridge (%s)", g_runtime.status);
    }
}

/* Callers hold g_lock. Releases the NDI runtime and forgets every resolved entry point. */
static void runtime_unload(void) {
    if (g_runtime.ready && g_runtime.api.destroy != NULL) g_runtime.api.destroy();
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
    result.id = "openmix.ndi.bridge";
    result.display_name = g_runtime.display;
    result.version = "1.4.0";
    result.vendor = "OpenMix reference plugins";
    result.license = "Apache-2.0";
    result.capabilities = CAP_NETWORK_SOURCE | CAP_NETWORK_SINK | CAP_TALLY;
    result.protocol = PROTOCOL_NDI;
    return result;
}

typedef struct Plugin {
    void *finder;
} Plugin;

static void *start(void *host) {
    Plugin *p;
    (void)host;
    p = (Plugin *)calloc(1, sizeof *p);
    if (p == NULL) return NULL;
    runtime_acquire();
    if (g_runtime.ready) {
        ndi_find_settings settings;
        settings.show_local_sources = 1;
        settings.groups = NULL;
        settings.extra_ips = NULL;
        omx_mutex_lock(&g_finder_lock);
        p->finder = g_runtime.api.find_create(&settings);
        omx_mutex_unlock(&g_finder_lock);
    }
    return p;
}

static void stop(void *ctx) {
    Plugin *p = (Plugin *)ctx;
    if (p == NULL) return;
    omx_mutex_lock(&g_finder_lock);
    if (p->finder != NULL) g_runtime.api.find_destroy(p->finder);
    p->finder = NULL;
    omx_mutex_unlock(&g_finder_lock);
    free(p);
    runtime_release();
}

static int32_t discover(void *ctx, DiscoveryCallback callback, void *user) {
    Plugin *p = (Plugin *)ctx;
    const ndi_source *sources;
    uint32_t count = 0, i;
    char encoded[900];
    char url[1024];
    if (p == NULL || !g_runtime.ready) return 0;
    omx_mutex_lock(&g_finder_lock);
    if (p->finder == NULL) {
        omx_mutex_unlock(&g_finder_lock);
        return 0;
    }
    g_runtime.api.find_wait(p->finder, 250);
    sources = g_runtime.api.find_sources(p->finder, &count);
    for (i = 0; sources != NULL && i < count; ++i) {
        if (sources[i].name == NULL) continue;
        omx_percent_encode(encoded, sizeof encoded, sources[i].name);
        snprintf(url, sizeof url, "ndi://%s", encoded);
        /* The finder owns `sources` until the lock is released, so call back under it. */
        callback(sources[i].name, url, user);
    }
    omx_mutex_unlock(&g_finder_lock);
    return 0;
}

typedef struct Source {
    void *receiver;
    uint8_t *video;
    size_t video_capacity;
    float *pending;
    size_t pending_len;
    float *audio;
} Source;

static void close_source(void *ctx) {
    Source *s = (Source *)ctx;
    if (s == NULL) return;
    if (s->receiver) g_runtime.api.recv_destroy(s->receiver);
    free(s->video);
    free(s->pending);
    free(s->audio);
    free(s);
}

static void *open_source(void *ctx, const char *url, uint32_t latency_ms) {
    char name[1024];
    ndi_recv_settings settings;
    Source *s;
    (void)ctx;
    (void)latency_ms;
    if (!g_runtime.ready || url == NULL || strncmp(url, "ndi://", 6) != 0 ||
        !omx_percent_decode(name, sizeof name, url + 6) || name[0] == '\0') {
        return NULL;
    }
    s = (Source *)calloc(1, sizeof *s);
    if (s == NULL) return NULL;
    s->pending = (float *)calloc(MAX_AUDIO_SAMPLES, sizeof(float));
    s->audio = (float *)calloc(MAX_AUDIO_SAMPLES, sizeof(float));
    memset(&settings, 0, sizeof settings);
    settings.source.name = name; /* copied by the runtime during creation */
    settings.color_format = NDI_COLOR_UYVY_BGRA;
    settings.bandwidth = NDI_BANDWIDTH_HIGHEST;
    settings.receiver_name = "OpenMix";
    if (s->pending && s->audio) s->receiver = g_runtime.api.recv_create(&settings);
    if (s->receiver == NULL) {
        close_source(s);
        return NULL;
    }
    return s;
}

/* The runtime states no buffer length, so a plane stride is the only bound: it must hold every
 * sample of a plane. Samples are read with memcpy because alignment is not guaranteed. */
static void queue_audio(Source *s, const ndi_audio_frame *a) {
    size_t frames, plane, second, i;
    if (a->fourcc != NDI_FLTP || a->sample_rate != 48000 || a->channels <= 0 || a->samples <= 0 ||
        a->channel_stride <= 0 || a->data == NULL) {
        return;
    }
    frames = (size_t)a->samples;
    if (frames > MAX_AUDIO_SAMPLES / 2) return;
    if (a->channel_stride % (int)sizeof(float) != 0) return;
    plane = (size_t)a->channel_stride / sizeof(float);
    if (plane < frames) return;
    second = a->channels > 1 ? plane : 0;
    if (s->pending_len + frames * 2 > MAX_AUDIO_SAMPLES) s->pending_len = 0;
    for (i = 0; i < frames; ++i) {
        s->pending[s->pending_len++] = omx_load_f32(a->data, i);
        s->pending[s->pending_len++] = omx_load_f32(a->data, second + i);
    }
}

static int32_t copy_video(Source *s, const ndi_video_frame *v, OpenMixVideoFrameC *out) {
    size_t row, tight, span, i, bytes_per_pixel;
    uint32_t format;
    int opaque = 0;
    if (v->data == NULL || v->width <= 0) return 0;
    if (v->fourcc == NDI_UYVY && v->width % 2 == 0) {
        format = PIXEL_UYVY;
        bytes_per_pixel = 2;
    } else if (v->fourcc == NDI_BGRA || v->fourcc == NDI_BGRX) {
        format = PIXEL_BGRA8;
        bytes_per_pixel = 4;
        opaque = v->fourcc == NDI_BGRX;
    } else if (v->fourcc == NDI_RGBA || v->fourcc == NDI_RGBX) {
        format = PIXEL_RGBA8;
        bytes_per_pixel = 4;
        opaque = v->fourcc == NDI_RGBX;
    } else {
        return 0;
    }
    /* Non-positive, oversized or overflowing geometry never reaches the row copy. The runtime
     * reports no buffer length; its stride-times-height contract is what `span` relies on. */
    if (!omx_check_image(v->width, v->height, v->line_stride, bytes_per_pixel,
                         OMX_MAX_RECV_FRAME_BYTES, &row, &tight, &span)) {
        return 0;
    }
    if (!omx_reserve(&s->video, &s->video_capacity, tight)) return -1;
    omx_pack_rows(s->video, v->data, row, (size_t)v->line_stride, (size_t)v->height);
    /* X formats leave the fourth byte undefined; BGRA/RGBA alpha stays straight. */
    if (opaque) {
        for (i = 3; i < tight; i += 4) s->video[i] = 255;
    }
    out->data = s->video;
    out->len = tight;
    out->width = (uint32_t)v->width;
    out->height = (uint32_t)v->height;
    out->pixel_format = format;
    out->pts_ns = omx_ticks_to_ns(v->timestamp);
    return 1;
}

static int32_t poll_video(void *ctx, OpenMixVideoFrameC *out) {
    Source *s = (Source *)ctx;
    int budget;
    for (budget = 0; budget < 16; ++budget) {
        ndi_video_frame video;
        ndi_audio_frame audio;
        int type;
        memset(&video, 0, sizeof video);
        memset(&audio, 0, sizeof audio);
        type = g_runtime.api.recv_capture(s->receiver, &video, &audio, NULL, 0);
        if (type == NDI_FRAME_AUDIO) {
            queue_audio(s, &audio);
            g_runtime.api.recv_free_audio(s->receiver, &audio);
        } else if (type == NDI_FRAME_VIDEO) {
            int32_t rc = copy_video(s, &video, out);
            g_runtime.api.recv_free_video(s->receiver, &video);
            if (rc != 0) return rc;
        } else {
            return 0;
        }
    }
    return 0;
}

static int32_t poll_audio(void *ctx, OpenMixAudioFrameC *out) {
    Source *s = (Source *)ctx;
    if (s->pending_len == 0) return 0;
    memcpy(s->audio, s->pending, s->pending_len * sizeof(float));
    out->samples = s->audio;
    out->sample_count = s->pending_len;
    out->sample_rate = 48000;
    out->channels = 2;
    out->start_sample_offset = 0;
    s->pending_len = 0;
    return 1;
}

static int32_t tally(void *ctx, uint8_t program, uint8_t preview) {
    Source *s = (Source *)ctx;
    ndi_tally t;
    t.on_program = program ? 1 : 0;
    t.on_preview = preview ? 1 : 0;
    return g_runtime.api.recv_set_tally(s->receiver, &t) ? 0 : -1;
}

typedef struct Sink {
    void *sender;
    uint8_t *audio;
    size_t audio_capacity;
} Sink;

static void close_sink(void *ctx) {
    Sink *s = (Sink *)ctx;
    if (s == NULL) return;
    if (s->sender) g_runtime.api.send_destroy(s->sender);
    free(s->audio);
    free(s);
}

static void *open_sink(void *ctx, const OpenMixSinkConfigC *config) {
    ndi_send_settings settings;
    Sink *s;
    (void)ctx;
    if (!g_runtime.ready || config == NULL || config->target == NULL || !config->target[0]) {
        return NULL;
    }
    s = (Sink *)calloc(1, sizeof *s);
    if (s == NULL) return NULL;
    settings.name = config->target; /* copied by the runtime during creation */
    settings.groups = NULL;
    settings.clock_video = 0;
    settings.clock_audio = 0;
    s->sender = g_runtime.api.send_create(&settings);
    if (s->sender == NULL) {
        close_sink(s);
        return NULL;
    }
    return s;
}

static int32_t push_video(void *ctx, const OpenMixVideoFrameC *in) {
    Sink *s = (Sink *)ctx;
    ndi_video_frame v;
    size_t row, rows, expected;
    memset(&v, 0, sizeof v);
    if (in->data == NULL || in->width == 0 || in->height == 0 || in->width > OMX_MAX_DIMENSION ||
        in->height > OMX_MAX_DIMENSION || in->len > OMX_MAX_SEND_FRAME_BYTES) {
        return -1;
    }
    rows = in->height;
    switch (in->pixel_format) {
    case PIXEL_BGRA8: v.fourcc = NDI_BGRA; row = (size_t)in->width * 4; break;
    case PIXEL_RGBA8: v.fourcc = NDI_RGBA; row = (size_t)in->width * 4; break;
    case PIXEL_UYVY:
        if (in->width % 2 != 0) return -1;
        v.fourcc = NDI_UYVY;
        row = (size_t)in->width * 2;
        break;
    case PIXEL_NV12:
        if (in->width % 2 != 0 || in->height % 2 != 0) return -1;
        v.fourcc = NDI_NV12;
        row = in->width;
        rows = (size_t)in->height + in->height / 2;
        break;
    default: return -1;
    }
    if (!omx_checked_mul_size(row, rows, &expected) || in->len != expected) return -1;
    v.width = (int)in->width;
    v.height = (int)in->height;
    v.frame_rate_n = 60;
    v.frame_rate_d = 1;
    v.aspect_ratio = (float)in->width / (float)in->height;
    v.frame_format = NDI_PROGRESSIVE;
    v.timecode = NDI_TIMECODE_SYNTHESIZE;
    /* Synchronous send: the runtime finishes with the buffer before returning. */
    v.data = (uint8_t *)(uintptr_t)in->data;
    v.line_stride = (int)row;
    g_runtime.api.send_video(s->sender, &v);
    return 0;
}

static int32_t push_audio(void *ctx, const OpenMixAudioFrameC *in) {
    Sink *s = (Sink *)ctx;
    ndi_audio_frame a;
    size_t frames, i;
    float *planes;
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
    memset(&a, 0, sizeof a);
    a.sample_rate = (int)in->sample_rate;
    a.channels = 2;
    a.samples = (int)frames;
    a.timecode = NDI_TIMECODE_SYNTHESIZE;
    a.fourcc = NDI_FLTP;
    a.data = s->audio;
    a.channel_stride = (int)(frames * sizeof(float));
    g_runtime.api.send_audio(s->sender, &a);
    return 0;
}

OPENMIX_EXPORT const OpenMixPluginVTable *openmix_plugin_v1_entry(void) {
    static const OpenMixPluginVTable table = {
        OPENMIX_PLUGIN_ABI_VERSION, sizeof(OpenMixPluginVTable), info, start, stop,
        discover, open_source, poll_video, poll_audio, tally, close_source,
        open_sink, push_video, push_audio, close_sink};
    return &table;
}
