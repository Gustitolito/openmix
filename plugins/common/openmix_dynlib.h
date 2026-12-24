/* SPDX-License-Identifier: Apache-2.0
 * Shared helpers for the OpenMix reference plugins: optional vendor runtimes are located and
 * loaded at run time with LoadLibraryA/dlopen. Nothing here links a vendor SDK.
 * Include this header before any other header.
 */
#ifndef OPENMIX_DYNLIB_H
#define OPENMIX_DYNLIB_H

#if defined(_WIN32)
#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
typedef HMODULE omx_lib;
typedef SRWLOCK omx_mutex;
#define OMX_MUTEX_INIT SRWLOCK_INIT
#define OMX_PATH_SEP "\\"
#else
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <dlfcn.h>
#include <pthread.h>
typedef void *omx_lib;
typedef pthread_mutex_t omx_mutex;
#define OMX_MUTEX_INIT PTHREAD_MUTEX_INITIALIZER
#define OMX_PATH_SEP "/"
#endif

#include <stddef.h>
#include <stdint.h>
#if defined(_MSC_VER)
#define OMX_API static __inline
#else
#define OMX_API static inline
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

OMX_API void omx_mutex_lock(omx_mutex *m) {
#if defined(_WIN32)
    AcquireSRWLockExclusive(m);
#else
    pthread_mutex_lock(m);
#endif
}

OMX_API void omx_mutex_unlock(omx_mutex *m) {
#if defined(_WIN32)
    ReleaseSRWLockExclusive(m);
#else
    pthread_mutex_unlock(m);
#endif
}

OMX_API omx_lib omx_lib_open(const char *path) {
    if (path == NULL || path[0] == '\0') return NULL;
#if defined(_WIN32)
    return LoadLibraryA(path);
#else
    return dlopen(path, RTLD_NOW | RTLD_LOCAL);
#endif
}

OMX_API void omx_lib_close(omx_lib lib) {
    if (lib == NULL) return;
#if defined(_WIN32)
    FreeLibrary(lib);
#else
    dlclose(lib);
#endif
}

/* Copies a resolved function address into `out` without a data-to-function pointer cast. */
OMX_API int omx_lib_sym(omx_lib lib, const char *name, void *out, size_t out_size) {
#if defined(_WIN32)
    FARPROC address = GetProcAddress(lib, name);
#else
    void *address = dlsym(lib, name);
#endif
    if (address == NULL || out_size != sizeof address) return 0;
    memcpy(out, &address, sizeof address);
    return 1;
}

#define OMX_SYM(lib, name, fn) omx_lib_sym((lib), (name), (void *)&(fn), sizeof(fn))

/* Bounded string copy that always terminates. */
OMX_API void omx_copy(char *dst, size_t size, const char *src) {
    size_t n;
    if (size == 0) return;
    n = src ? strlen(src) : 0;
    if (n >= size) n = size - 1;
    if (n) memcpy(dst, src, n);
    dst[n] = '\0';
}

/* Writes "<dir><sep><file>" into `out`. Returns 0 when it would be truncated, so a clipped path
 * is never handed to the loader. */
OMX_API int omx_join_path(char *out, size_t size, const char *dir, const char *file) {
    int n = snprintf(out, size, "%s" OMX_PATH_SEP "%s", dir, file);
    return n >= 0 && (size_t)n < size;
}

/* Loads the first available candidate:
 *   1. the full path in environment variable `path_env`, when set (no fallback);
 *   2. `<dir>/<file>` for each directory variable in `dir_envs` and each file name;
 *   3. each file name through the OS loader search path.
 * Defining OPENMIX_FORCE_MISSING_RUNTIME skips the search, as if nothing were installed.
 * On failure `status` explains what was tried. */
OMX_API omx_lib omx_lib_find(const char *path_env, const char *const *dir_envs,
                            const char *const *names, char *status, size_t status_size) {
#if defined(OPENMIX_FORCE_MISSING_RUNTIME)
    /* Conformance builds never touch a vendor runtime that happens to be installed. */
    (void)path_env;
    (void)dir_envs;
    snprintf(status, status_size, "runtime not installed (%s)", names[0]);
    return NULL;
#else
    char path[1024];
    const char *value = path_env ? getenv(path_env) : NULL;
    omx_lib lib;
    size_t d, n;
    if (value != NULL && value[0] != '\0') {
        lib = omx_lib_open(value);
        if (lib == NULL) {
            snprintf(status, status_size, "%s does not name a loadable library", path_env);
        }
        return lib;
    }
    for (d = 0; dir_envs != NULL && dir_envs[d] != NULL; ++d) {
        const char *dir = getenv(dir_envs[d]);
        if (dir == NULL || dir[0] == '\0') continue;
        for (n = 0; names[n] != NULL; ++n) {
            if (!omx_join_path(path, sizeof path, dir, names[n])) continue;
            lib = omx_lib_open(path);
            if (lib != NULL) return lib;
        }
    }
    for (n = 0; names[n] != NULL; ++n) {
        lib = omx_lib_open(names[n]);
        if (lib != NULL) return lib;
    }
    snprintf(status, status_size, "runtime not installed (%s)", names[0]);
    return NULL;
#endif
}

/* ---- Overflow-safe size arithmetic and limits for data that comes from a vendor runtime. ---- */
#define OMX_MAX_DIMENSION 16384
#define OMX_MAX_RECV_FRAME_BYTES ((size_t)64 * 1024 * 1024)
#define OMX_MAX_SEND_FRAME_BYTES ((size_t)0x7FFFFFFF)
#define OMX_MAX_SAMPLE_RATE 384000

OMX_API int omx_checked_mul_size(size_t a, size_t b, size_t *out) {
    if (a != 0 && b > SIZE_MAX / a) return 0;
    *out = a * b;
    return 1;
}

OMX_API int omx_checked_add_size(size_t a, size_t b, size_t *out) {
    if (b > SIZE_MAX - a) return 0;
    *out = a + b;
    return 1;
}

/* Validates a strided image described by signed runtime fields. Rejects non-positive or
 * oversized dimensions, a stride shorter than a row, a tight size above `max_bytes` and any
 * arithmetic overflow. On success `*row_bytes` is the bytes of pixels per row, `*tight` the
 * packed size and `*span` the bytes a reader touches, `(rows - 1) * stride + row_bytes`; callers
 * that know the buffer length must check it against `*span` before reading. */
OMX_API int omx_check_image(int width, int height, int stride, size_t bytes_per_pixel,
                            size_t max_bytes, size_t *row_bytes, size_t *tight, size_t *span) {
    size_t last;
    if (width <= 0 || height <= 0 || stride <= 0) return 0;
    if (width > OMX_MAX_DIMENSION || height > OMX_MAX_DIMENSION) return 0;
    if (!omx_checked_mul_size((size_t)width, bytes_per_pixel, row_bytes)) return 0;
    if ((size_t)stride < *row_bytes) return 0;
    if (!omx_checked_mul_size(*row_bytes, (size_t)height, tight) || *tight > max_bytes) return 0;
    if (!omx_checked_mul_size((size_t)height - 1, (size_t)stride, &last)) return 0;
    if (!omx_checked_add_size(last, *row_bytes, span)) return 0;
    /* A huge stride must not describe a source span far past any frame the host would accept. */
    return *span <= max_bytes;
}

/* Reads float number `index` from a possibly unaligned byte buffer. */
OMX_API float omx_load_f32(const void *base, size_t index) {
    float value;
    memcpy(&value, (const uint8_t *)base + index * sizeof value, sizeof value);
    return value;
}

/* 100 ns ticks to nanoseconds; negative or overflowing stamps become 0. */
OMX_API uint64_t omx_ticks_to_ns(int64_t ticks) {
    return ticks > 0 && ticks <= INT64_MAX / 100 ? (uint64_t)ticks * 100u : 0u;
}

/* Copies `rows` rows of `row_bytes` from a strided source into a tightly packed buffer. */
OMX_API void omx_pack_rows(uint8_t *dst, const uint8_t *src, size_t row_bytes, size_t stride,
                          size_t rows) {
    size_t r;
    if (stride == row_bytes) {
        memcpy(dst, src, row_bytes * rows);
        return;
    }
    for (r = 0; r < rows; ++r) memcpy(dst + r * row_bytes, src + r * stride, row_bytes);
}

/* Grows a heap buffer to at least `size` bytes. Returns 0 on allocation failure. */
OMX_API int omx_reserve(uint8_t **buffer, size_t *capacity, size_t size) {
    uint8_t *grown;
    if (*capacity >= size) return 1;
    grown = (uint8_t *)realloc(*buffer, size);
    if (grown == NULL) return 0;
    *buffer = grown;
    *capacity = size;
    return 1;
}

/* Percent-decodes `src` into `dst`. Returns 0 for malformed escapes or overflow. */
OMX_API int omx_percent_decode(char *dst, size_t size, const char *src) {
    size_t o = 0;
    while (*src) {
        int c = (unsigned char)*src;
        if (c == '%') {
            unsigned value = 0;
            int i;
            for (i = 1; i <= 2; ++i) {
                int h = (unsigned char)src[i];
                value <<= 4;
                if (h >= '0' && h <= '9') value |= (unsigned)(h - '0');
                else if (h >= 'a' && h <= 'f') value |= (unsigned)(h - 'a' + 10);
                else if (h >= 'A' && h <= 'F') value |= (unsigned)(h - 'A' + 10);
                else return 0;
            }
            if (value == 0) return 0;
            c = (int)value;
            src += 3;
        } else {
            ++src;
        }
        if (o + 1 >= size) return 0;
        dst[o++] = (char)c;
    }
    dst[o] = '\0';
    return 1;
}

/* Percent-encodes `src` (RFC 3986 unreserved characters stay literal). */
OMX_API void omx_percent_encode(char *dst, size_t size, const char *src) {
    static const char hex[] = "0123456789ABCDEF";
    size_t o = 0;
    for (; *src && o + 4 < size; ++src) {
        unsigned char c = (unsigned char)*src;
        if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
            c == '-' || c == '.' || c == '_' || c == '~') {
            dst[o++] = (char)c;
        } else {
            dst[o++] = '%';
            dst[o++] = hex[c >> 4];
            dst[o++] = hex[c & 15];
        }
    }
    if (size) dst[o < size ? o : size - 1] = '\0';
}

#endif
