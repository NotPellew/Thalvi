// The part of libpulse's interface that `tape_linux.c` uses, in libpulse's own names. The library is loaded only when a call
// is recorded, so that dictating needs neither it nor, to build, its headers. It has kept these types since version 1.0.
#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct pa_threaded_mainloop pa_threaded_mainloop;
typedef struct pa_mainloop_api pa_mainloop_api;
typedef struct pa_context pa_context;
typedef struct pa_stream pa_stream;
typedef struct pa_operation pa_operation;

typedef struct {
    int format;
    uint32_t rate;
    uint8_t channels;
} pa_sample_spec;

typedef struct {
    uint32_t maxlength, tlength, prebuf, minreq, fragsize;
} pa_buffer_attr;

// Followed by fields that are not used here. libpulse makes it, never this program.
typedef struct {
    const char *user_name, *host_name, *server_version, *server_name;
    pa_sample_spec sample_spec;
    const char *default_sink_name, *default_source_name;
} pa_server_info;

enum { PA_SAMPLE_S16LE = 3 };
enum { PA_CONTEXT_NOAUTOSPAWN = 0x0001 };
enum { PA_CONTEXT_READY = 4, PA_CONTEXT_FAILED = 5, PA_CONTEXT_TERMINATED = 6 };
enum { PA_STREAM_READY = 2, PA_STREAM_FAILED = 3, PA_STREAM_TERMINATED = 4 };
enum { PA_SUBSCRIPTION_MASK_SERVER = 0x0080 };
enum {
    PA_STREAM_INTERPOLATE_TIMING = 0x0002,
    PA_STREAM_AUTO_TIMING_UPDATE = 0x0008,
    PA_STREAM_DONT_MOVE = 0x0200,
    PA_STREAM_ADJUST_LATENCY = 0x2000,
};

typedef void (*pa_context_notify_cb_t)(pa_context *context, void *user);
typedef void (*pa_context_subscribe_cb_t)(pa_context *context, int event, uint32_t index, void *user);
typedef void (*pa_server_info_cb_t)(pa_context *context, const pa_server_info *info, void *user);
typedef void (*pa_stream_notify_cb_t)(pa_stream *stream, void *user);
typedef void (*pa_stream_request_cb_t)(pa_stream *stream, size_t bytes, void *user);

// Every function that is used: its result, its name after `pa_`, and its parameters.
#define PULSE_FUNCTIONS(F) \
    F(pa_threaded_mainloop *, threaded_mainloop_new, (void)) \
    F(void, threaded_mainloop_free, (pa_threaded_mainloop *)) \
    F(int, threaded_mainloop_start, (pa_threaded_mainloop *)) \
    F(void, threaded_mainloop_stop, (pa_threaded_mainloop *)) \
    F(void, threaded_mainloop_lock, (pa_threaded_mainloop *)) \
    F(void, threaded_mainloop_unlock, (pa_threaded_mainloop *)) \
    F(pa_mainloop_api *, threaded_mainloop_get_api, (pa_threaded_mainloop *)) \
    F(pa_context *, context_new, (pa_mainloop_api *, const char *)) \
    F(void, context_unref, (pa_context *)) \
    F(int, context_connect, (pa_context *, const char *, int, const void *)) \
    F(void, context_disconnect, (pa_context *)) \
    F(int, context_get_state, (const pa_context *)) \
    F(int, context_errno, (const pa_context *)) \
    F(void, context_set_state_callback, (pa_context *, pa_context_notify_cb_t, void *)) \
    F(void, context_set_subscribe_callback, (pa_context *, pa_context_subscribe_cb_t, void *)) \
    F(pa_operation *, context_subscribe, (pa_context *, int, void *, void *)) \
    F(pa_operation *, context_get_server_info, (pa_context *, pa_server_info_cb_t, void *)) \
    F(void, operation_unref, (pa_operation *)) \
    F(const char *, strerror, (int)) \
    F(pa_stream *, stream_new, (pa_context *, const char *, const pa_sample_spec *, const void *)) \
    F(void, stream_unref, (pa_stream *)) \
    F(int, stream_connect_record, (pa_stream *, const char *, const pa_buffer_attr *, int)) \
    F(int, stream_disconnect, (pa_stream *)) \
    F(int, stream_get_state, (const pa_stream *)) \
    F(void, stream_set_state_callback, (pa_stream *, pa_stream_notify_cb_t, void *)) \
    F(void, stream_set_read_callback, (pa_stream *, pa_stream_request_cb_t, void *)) \
    F(size_t, stream_readable_size, (const pa_stream *)) \
    F(int, stream_get_latency, (pa_stream *, uint64_t *, int *)) \
    F(int, stream_peek, (pa_stream *, const void **, size_t *)) \
    F(int, stream_drop, (pa_stream *))
