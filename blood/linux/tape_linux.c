// Records what the computer plays and the microphone at once, as 16 kHz mono, and follows the default devices. Through the
// sound server's PulseAudio interface, which PipeWire has too, because ALSA cannot record what is played. Each packet keeps
// the moment it was heard, so that both sides stay together. Also what a recording needs besides sound: an orderly end when it
// is told to stop, notifications, and the state of a Thalvi that runs meanwhile.
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#include "pulse.h"

extern char **environ;

enum { SIDES = 2, RATE = 16000 };
// Audio per packet: 50 ms. The server's own choice can be two seconds, which a crash loses.
enum { PACKET = RATE / 20 };
// What waits while the disk is slow: 30 seconds for each side. Beyond that audio is lost, and the track is silent there.
enum { ROOM = 30 * RATE, MARKS = 2048 };

// Audio that was heard `at` microseconds after the start.
typedef struct {
    uint64_t at;
    uint32_t count;
} mark_t;

typedef struct {
    pa_stream *stream;
    char device[256];
    bool runs;
    // Why there is no stream; it stays until there is one.
    char reason[256];
    pthread_mutex_t lock;
    size_t at, count, mark, marks;
    int16_t samples[ROOM];
    mark_t heard[MARKS];
} side_t;

static struct {
#define F(result, name, parameters) result(*name) parameters;
    PULSE_FUNCTIONS(F)
#undef F
} pa;

static side_t *sides;
static pa_threaded_mainloop *loop;
static pa_context *context;
static struct timespec start;

static bool load(void) {
    static bool loaded;
    if (loaded) return true;
    void *library = dlopen("libpulse.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!library) return false;
#define F(result, name, parameters) \
    if (!(*(void **)&pa.name = dlsym(library, "pa_" #name))) return false;
    PULSE_FUNCTIONS(F)
#undef F
    return loaded = true;
}

// Microseconds since the recording started.
uint64_t thalvi_tape_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)((now.tv_sec - start.tv_sec) * 1000000 + (now.tv_nsec - start.tv_nsec) / 1000);
}

static void fail(side_t *side, const char *reason) {
    pthread_mutex_lock(&side->lock);
    side->runs = false;
    snprintf(side->reason, sizeof side->reason, "%s", reason);
    pthread_mutex_unlock(&side->lock);
}

static void let_go(side_t *side) {
    if (!side->stream) return;
    pa.stream_set_state_callback(side->stream, nullptr, nullptr);
    pa.stream_set_read_callback(side->stream, nullptr, nullptr);
    pa.stream_disconnect(side->stream);
    pa.stream_unref(side->stream);
    side->stream = nullptr;
    side->device[0] = 0;
}

static void keep(side_t *side, uint64_t at, const int16_t *samples, size_t count) {
    pthread_mutex_lock(&side->lock);
    if (count > 0 && side->count + count <= ROOM && side->marks < MARKS) {
        for (size_t i = 0; i < count; i++) side->samples[(side->at + side->count + i) % ROOM] = samples[i];
        side->heard[(side->mark + side->marks) % MARKS] = (mark_t){at, (uint32_t)count};
        side->count += count;
        side->marks++;
    }
    pthread_mutex_unlock(&side->lock);
}

static void on_audio(pa_stream *stream, size_t bytes, void *user) {
    (void)bytes;
    while (pa.stream_readable_size(stream) > 0) {
        const void *data;
        size_t size = 0;
        uint64_t age = 0;
        int ahead = 0;
        // How long ago the next sample was heard. Before the first timing arrives, a packet is taken to be new.
        bool known = pa.stream_get_latency(stream, &age, &ahead) >= 0;
        uint64_t now = thalvi_tape_now();
        if (pa.stream_peek(stream, &data, &size) < 0 || size == 0) return;
        size_t count = size / sizeof(int16_t);
        if (!known) age = count * 1000000 / RATE;
        if (ahead) age = 0;
        // Without data it is a hole, which the track fills with silence.
        if (data) keep(user, age < now ? now - age : 0, data, count);
        pa.stream_drop(stream);
    }
}

static void on_stream(pa_stream *stream, void *user) {
    side_t *side = user;
    int state = pa.stream_get_state(stream);
    if (state == PA_STREAM_READY) {
        pthread_mutex_lock(&side->lock);
        side->runs = true;
        side->reason[0] = 0;
        pthread_mutex_unlock(&side->lock);
    } else if (state == PA_STREAM_FAILED || state == PA_STREAM_TERMINATED) {
        fail(side, state == PA_STREAM_FAILED ? pa.strerror(pa.context_errno(context)) : "the device is gone");
        // The next look at the devices opens another; one stream cannot be freed in its own call.
        side->device[0] = 0;
    }
}

// Records `side` from `device`, unless it does already.
static void open_side(side_t *side, const char *device) {
    if (side->stream && strcmp(side->device, device) == 0) return;
    let_go(side);
    pa_sample_spec spec = {.format = PA_SAMPLE_S16LE, .rate = RATE, .channels = 1};
    pa_buffer_attr buffer = {UINT32_MAX, UINT32_MAX, UINT32_MAX, UINT32_MAX, PACKET * sizeof(int16_t)};
    side->stream = pa.stream_new(context, "Transcript", &spec, nullptr);
    if (!side->stream) {
        fail(side, pa.strerror(pa.context_errno(context)));
        return;
    }
    snprintf(side->device, sizeof side->device, "%s", device);
    pa.stream_set_state_callback(side->stream, on_stream, side);
    pa.stream_set_read_callback(side->stream, on_audio, side);
    int flags = PA_STREAM_INTERPOLATE_TIMING | PA_STREAM_AUTO_TIMING_UPDATE | PA_STREAM_ADJUST_LATENCY | PA_STREAM_DONT_MOVE;
    if (pa.stream_connect_record(side->stream, device, &buffer, flags) < 0) {
        fail(side, pa.strerror(pa.context_errno(context)));
        let_go(side);
    }
}

static void on_devices(pa_context *c, const pa_server_info *info, void *user) {
    (void)c, (void)user;
    char monitor[256];
    if (!info) return;
    if (info->default_sink_name && *info->default_sink_name) {
        snprintf(monitor, sizeof monitor, "%s.monitor", info->default_sink_name);
        open_side(&sides[0], monitor);
    } else {
        let_go(&sides[0]);
        fail(&sides[0], "there is no output device");
    }
    // Without a microphone, the server offers what the computer plays as the default one.
    const char *source = info->default_source_name;
    size_t length = source ? strlen(source) : 0;
    if (length == 0 || (length >= 8 && strcmp(source + length - 8, ".monitor") == 0)) {
        let_go(&sides[1]);
        fail(&sides[1], "there is no microphone");
    } else {
        open_side(&sides[1], source);
    }
}

static void done(pa_operation *operation) {
    if (operation) pa.operation_unref(operation);
}

static void on_change(pa_context *c, int event, uint32_t index, void *user) {
    (void)event, (void)index, (void)user;
    done(pa.context_get_server_info(c, on_devices, nullptr));
}

static void on_context(pa_context *c, void *user) {
    (void)user;
    int state = pa.context_get_state(c);
    if (state == PA_CONTEXT_READY) {
        pa.context_set_subscribe_callback(c, on_change, nullptr);
        done(pa.context_subscribe(c, PA_SUBSCRIPTION_MASK_SERVER, nullptr, nullptr));
        done(pa.context_get_server_info(c, on_devices, nullptr));
    } else if (state == PA_CONTEXT_FAILED || state == PA_CONTEXT_TERMINATED) {
        for (int i = 0; i < SIDES; i++) fail(&sides[i], "the sound server is gone");
    }
}

static void disconnect(void) {
    for (int i = 0; i < SIDES; i++) let_go(&sides[i]);
    if (!context) return;
    pa.context_set_state_callback(context, nullptr, nullptr);
    pa.context_set_subscribe_callback(context, nullptr, nullptr);
    pa.context_disconnect(context);
    pa.context_unref(context);
    context = nullptr;
}

static void connect_again(void) {
    disconnect();
    context = pa.context_new(pa.threaded_mainloop_get_api(loop), "Thalvi transcript");
    if (!context) return;
    pa.context_set_state_callback(context, on_context, nullptr);
    if (pa.context_connect(context, nullptr, PA_CONTEXT_NOAUTOSPAWN, nullptr) < 0) {
        for (int i = 0; i < SIDES; i++) fail(&sides[i], "the sound server does not answer");
    }
}

// Opens again what is not open: the server after a restart, and devices that failed. To be called about once a second.
void thalvi_tape_tend(void) {
    if (!loop) return;
    pa.threaded_mainloop_lock(loop);
    int state = context ? pa.context_get_state(context) : PA_CONTEXT_FAILED;
    if (state == PA_CONTEXT_FAILED || state == PA_CONTEXT_TERMINATED) connect_again();
    // This also finds a default device whose change the server did not tell.
    else if (state == PA_CONTEXT_READY) done(pa.context_get_server_info(context, on_devices, nullptr));
    pa.threaded_mainloop_unlock(loop);
}

// For a stream that is open but delivers nothing, or never got ready.
void thalvi_tape_reopen(uint32_t which) {
    side_t *side = &sides[which % SIDES];
    if (!loop) return;
    pa.threaded_mainloop_lock(loop);
    let_go(side);
    // Neither open nor failed, which is being opened.
    fail(side, "");
    if (context && pa.context_get_state(context) == PA_CONTEXT_READY) done(pa.context_get_server_info(context, on_devices, nullptr));
    pa.threaded_mainloop_unlock(loop);
}

void thalvi_tape_stop(void) {
    if (!loop) return;
    pa.threaded_mainloop_lock(loop);
    disconnect();
    pa.threaded_mainloop_unlock(loop);
    pa.threaded_mainloop_stop(loop);
    pa.threaded_mainloop_free(loop);
    loop = nullptr;
}

// Starts recording both sides; the moment of this call is 0. Nonzero when there is no sound server's library.
// `thalvi_tape_state` tells how each side does.
int32_t thalvi_tape_start(void) {
    if (!load()) return 1;
    if (!sides) {
        sides = calloc(SIDES, sizeof *sides);
        if (!sides) return 1;
        for (int i = 0; i < SIDES; i++) pthread_mutex_init(&sides[i].lock, nullptr);
    }
    clock_gettime(CLOCK_MONOTONIC, &start);
    loop = pa.threaded_mainloop_new();
    if (!loop) return 1;
    // The program's signals are for its own threads.
    sigset_t all, before;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int failed = pa.threaded_mainloop_start(loop);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (failed < 0) {
        pa.threaded_mainloop_free(loop);
        loop = nullptr;
        return 1;
    }
    pa.threaded_mainloop_lock(loop);
    connect_again();
    pa.threaded_mainloop_unlock(loop);
    return 0;
}

// 1 when `which` is being recorded, 0 while it is being opened, and -1 when that failed; then `out` gets the reason.
int32_t thalvi_tape_state(uint32_t which, char *out, size_t room, uint64_t *length) {
    side_t *side = &sides[which % SIDES];
    pthread_mutex_lock(&side->lock);
    size_t size = strlen(side->reason);
    *length = size < room ? size : room;
    memcpy(out, side->reason, *length);
    int32_t state = side->runs ? 1 : size > 0 ? -1 : 0;
    pthread_mutex_unlock(&side->lock);
    return state;
}

// Copies the next packet of `which` and returns its length, 0 without one. `at` is when it was heard. One that does not fit is
// handed out in parts.
uint64_t thalvi_tape_read(uint32_t which, uint64_t *at, int16_t *out, size_t room) {
    side_t *side = &sides[which % SIDES];
    pthread_mutex_lock(&side->lock);
    size_t count = 0;
    if (side->marks > 0) {
        mark_t *mark = &side->heard[side->mark];
        count = mark->count < room ? mark->count : room;
        *at = mark->at;
        for (size_t i = 0; i < count; i++) out[i] = side->samples[(side->at + i) % ROOM];
        side->at = (side->at + count) % ROOM;
        side->count -= count;
        mark->at += count * 1000000 / RATE;
        mark->count -= (uint32_t)count;
        if (mark->count == 0) {
            side->mark = (side->mark + 1) % MARKS;
            side->marks--;
        }
    }
    pthread_mutex_unlock(&side->lock);
    return count;
}

static atomic_int ended;
static char farewell[1024];
static atomic_size_t farewell_length;

static void on_signal(int signal) {
    size_t length = atomic_load(&farewell_length);
    if (length > 0) {
        ssize_t written = write(STDERR_FILENO, farewell, length);
        _exit(written < 0 ? 2 : 1);
    }
    atomic_store(&ended, signal == SIGINT ? 1 : 2);
}

// From now on Ctrl+C and being told to quit only make `thalvi_tape_ended` say so. The process gets a name of its own, so that
// `thalvi quit`, and an installer, leave a recording alone.
void thalvi_tape_attend(void) {
    struct sigaction action = {.sa_handler = on_signal, .sa_flags = SA_RESTART};
    sigemptyset(&action.sa_mask);
    sigaction(SIGINT, &action, nullptr);
    sigaction(SIGTERM, &action, nullptr);
    sigaction(SIGHUP, &action, nullptr);
    int name = open("/proc/self/comm", O_WRONLY | O_CLOEXEC);
    if (name < 0) return;
    // Without the name, everything else still works.
    if (write(name, "thalvi-call", 11) < 0) errno = 0;
    close(name);
}

// Has the recording of `process` end, as Ctrl+C does. Nonzero when there is none.
int32_t thalvi_tape_tell(uint64_t process) { return kill((pid_t)process, SIGINT) == 0 ? 0 : 1; }

// The desktop's own file says that; see `documents_folder`.
uint64_t thalvi_tape_documents(char *out, size_t room) {
    (void)out, (void)room;
    return 0;
}

// 1 after Ctrl+C, 2 when the session or the terminal is going away, 0 before.
int32_t thalvi_tape_ended(void) { return atomic_load(&ended); }

// From now on both end the program at once, with `text` as its last words. Everything it leaves behind is on disk.
void thalvi_tape_farewell(const char *text, size_t length) {
    if (length > sizeof farewell) length = sizeof farewell;
    memcpy(farewell, text, length);
    atomic_store(&farewell_length, length);
}

// Shows a notification, for a recording that a key started or stopped. Without `notify-send` the terminal still has it.
void thalvi_tape_notify(const char *title, size_t title_length, const char *text, size_t length) {
    char head[128], body[1024];
    pid_t child;
    posix_spawn_file_actions_t files;
    snprintf(head, sizeof head, "%.*s", (int)title_length, title);
    snprintf(body, sizeof body, "%.*s", (int)length, text);
    posix_spawn_file_actions_init(&files);
    for (int fd = 0; fd < 3; fd++) posix_spawn_file_actions_addopen(&files, fd, "/dev/null", O_RDWR, 0);
    // Nobody waits for it; it ends with this program at the latest.
    posix_spawnp(&child, "notify-send", &files, nullptr, (char *[]){"notify-send", "--app-name=Thalvi in Blood", head, body, nullptr}, environ);
    posix_spawn_file_actions_destroy(&files);
}

// Asks the released Thalvi, which runs beside or instead of this one, for its state. Returns the answer's length, -1 when it
// does not run, and -2 when it does not say.
int64_t thalvi_tape_ask(char *out, size_t room) {
    static const char request[] = "{\"command\":\"state\"}\n";
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    struct sockaddr_un place = {.sun_family = AF_UNIX};
    if (!runtime || *runtime != '/') return -1;
    if (snprintf(place.sun_path, sizeof place.sun_path, "%s/thalvi.sock", runtime) >= (int)sizeof place.sun_path) return -1;
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -2;
    struct timeval patience = {.tv_usec = 400000};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &patience, sizeof patience);
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &patience, sizeof patience);
    int64_t result = -2;
    if (connect(fd, (struct sockaddr *)&place, sizeof place) < 0) {
        result = errno == ENOENT || errno == ECONNREFUSED ? -1 : -2;
    } else if (send(fd, request, sizeof request - 1, MSG_NOSIGNAL) == sizeof request - 1) {
        size_t length = 0;
        ssize_t got;
        while (length < room && !memchr(out, '\n', length) && (got = recv(fd, out + length, room - length, 0)) > 0) length += (size_t)got;
        const char *end = memchr(out, '\n', length);
        if (end) result = end - out;
    }
    close(fd);
    return result;
}
