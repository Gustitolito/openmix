/* SPDX-License-Identifier: Apache-2.0 */
#ifndef OPENMIX_PLUGIN_V1_H
#define OPENMIX_PLUGIN_V1_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
#ifdef _WIN32
#define OPENMIX_EXPORT __declspec(dllexport)
#else
#define OPENMIX_EXPORT __attribute__((visibility("default")))
#endif
#define OPENMIX_PLUGIN_ABI_VERSION 1u
#define CAP_NETWORK_SOURCE 1u
#define CAP_NETWORK_SINK 2u
#define CAP_HARDWARE_SDI_SOURCE 4u
#define CAP_HARDWARE_SDI_SINK 8u
#define CAP_TALLY 16u
#define PROTOCOL_NDI 1u
#define PROTOCOL_WEBRTC 2u
#define PROTOCOL_SDI 3u
#define PROTOCOL_OMT 4u
#define PROTOCOL_CUSTOM 100u
#define PIXEL_RGBA8 1u
#define PIXEL_BGRA8 2u
#define PIXEL_NV12 3u
#define PIXEL_YUV420P 4u
#define PIXEL_UYVY 5u
#define PIXEL_YUY2 6u
#define PIXEL_P010LE 7u

typedef struct OpenMixPluginInfo {
    const char * id;
    const char * display_name;
    const char * version;
    const char * vendor;
    const char * license;
    uint32_t capabilities;
    uint32_t protocol;
} OpenMixPluginInfo;

typedef struct OpenMixVideoFrameC {
    const uint8_t * data;
    size_t len;
    uint32_t width;
    uint32_t height;
    uint32_t pixel_format;
    uint64_t pts_ns;
} OpenMixVideoFrameC;

typedef struct OpenMixAudioFrameC {
    const float * samples;
    size_t sample_count;
    uint32_t sample_rate;
    uint32_t channels;
    uint64_t start_sample_offset;
} OpenMixAudioFrameC;

typedef struct OpenMixSinkConfigC {
    const char * target;
    uint32_t pixel_format;
} OpenMixSinkConfigC;

typedef void (*DiscoveryCallback)(const char *name, const char *url, void *user_data);
typedef struct OpenMixPluginVTable {
    uint32_t abi_version;
    uint32_t struct_size;
    OpenMixPluginInfo (*get_info)(void);
    void * (*init)(void *);
    void (*shutdown)(void *);
    int32_t (*discover_sources)(void *, DiscoveryCallback, void *);
    void * (*open_source)(void *, const char *, uint32_t);
    int32_t (*poll_source_video)(void *, OpenMixVideoFrameC *);
    int32_t (*poll_source_audio)(void *, OpenMixAudioFrameC *);
    int32_t (*set_source_tally)(void *, uint8_t, uint8_t);
    void (*close_source)(void *);
    void * (*open_sink)(void *, const OpenMixSinkConfigC *);
    int32_t (*push_sink_video)(void *, const OpenMixVideoFrameC *);
    int32_t (*push_sink_audio)(void *, const OpenMixAudioFrameC *);
    void (*close_sink)(void *);
} OpenMixPluginVTable;

OPENMIX_EXPORT const OpenMixPluginVTable *openmix_plugin_v1_entry(void);
#ifdef __cplusplus
}
#endif
#endif
