/* SPDX-License-Identifier: Apache-2.0
 * Minimal C99 source. Build instructions in ../PLUGIN_DEVELOPMENT.md.
 */
#include "openmix_plugin_v1.h"
#include <stdlib.h>
#include <string.h>

#ifndef EXAMPLE_ABI
#define EXAMPLE_ABI OPENMIX_PLUGIN_ABI_VERSION
#endif

typedef struct Source {
    uint8_t pixels[16];
    float stereo[2];
} Source;

static OpenMixPluginInfo info(void) {
    OpenMixPluginInfo result = {
        "example.camera", "Example Camera", "1.0", "OpenMix", "Apache-2.0",
        CAP_NETWORK_SOURCE | CAP_TALLY, PROTOCOL_CUSTOM
    };
    return result;
}

static void *start(void *host) {
    (void)host;
    return calloc(1, 1);
}

static void release(void *ctx) { free(ctx); }

static int32_t discover(void *ctx, DiscoveryCallback callback, void *user) {
    (void)ctx;
    callback("Tally light", "example://camera", user);
    return 0;
}

static void *open_camera(void *ctx, const char *url, uint32_t latency_ms) {
    (void)ctx;
    (void)latency_ms;
    if (strcmp(url, "example://camera") != 0) return NULL;
    return calloc(1, sizeof(Source));
}

static int32_t tally(void *ctx, uint8_t program, uint8_t preview) {
    Source *source = (Source *)ctx;
    unsigned i;
    for (i = 0; i < sizeof(source->pixels); i += 4) {
        source->pixels[i] = program ? 255 : 0;
        source->pixels[i + 1] = preview ? 255 : 0;
        source->pixels[i + 3] = 255;
    }
    return 0;
}

static int32_t video(void *ctx, OpenMixVideoFrameC *out) {
    Source *source = (Source *)ctx;
    out->data = source->pixels;
    out->len = sizeof(source->pixels);
    out->width = out->height = 2;
    out->pixel_format = PIXEL_RGBA8;
    out->pts_ns = 0;
    return 1;
}

static int32_t audio(void *ctx, OpenMixAudioFrameC *out) {
    Source *source = (Source *)ctx;
    out->samples = source->stereo;
    out->sample_count = 2;
    out->sample_rate = 48000;
    out->channels = 2;
    out->start_sample_offset = 0;
    return 1;
}

OPENMIX_EXPORT const OpenMixPluginVTable *openmix_plugin_v1_entry(void) {
    static const OpenMixPluginVTable table = {
        EXAMPLE_ABI, sizeof(OpenMixPluginVTable), info, start, release,
        discover, open_camera, video, audio, tally, release,
        NULL, NULL, NULL, NULL
    };
    return &table;
}
