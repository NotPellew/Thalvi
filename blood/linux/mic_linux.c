// A microphone through ALSA, as mono 32-bit float. PipeWire and PulseAudio both answer to ALSA's `default`.
// A thread of its own opens, reads and closes it, because PipeWire's ALSA plugin waits forever while the sound
// system is stuck, and the app must go on. Every failure is a negative errno.
#include <alsa/asoundlib.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { RATE = 48000 };
// Audio waits here while a speech session opens: first in the ring, then in ALSA's buffer.
enum { BUFFER_US = 2000000, PERIOD_US = 10000 };
// How long opening and closing may take before the thread is left alone with it, and how many may be.
enum { PATIENCE_MS = 1000, MAX_STUCK = 4 };

typedef struct {
    char *name;
    pthread_mutex_t lock;
    pthread_cond_t changed;
    float *ring;
    size_t room, at, count;
    uint32_t rate;
    uint32_t gaps;  // In the audio since they were last asked for.
    int err;  // Why it ended, or 0.
    bool open, closing, done;
    bool left;  // The app no longer waits, so the thread frees this.
} mic_t;

static atomic_int stuck;

// alsa-lib writes its own lines to stderr otherwise; the app reports the returned code.
static void quiet(const char *file, int line, const char *function, int err, const char *format, ...) {
    (void)file, (void)line, (void)function, (void)err, (void)format;
}

static void mic_free(mic_t *mic) {
    pthread_mutex_destroy(&mic->lock);
    pthread_cond_destroy(&mic->changed);
    free(mic->ring);
    free(mic->name);
    free(mic);
}

// ALSA's name for the first device listed as `wanted`: the first line of its description, as in Thalvi and the
// settings window. Null when there is none.
static char *find_named(const char *wanted) {
    void **hints;
    char *found = nullptr;
    if (snd_device_name_hint(-1, "pcm", &hints) < 0) return nullptr;
    for (void **hint = hints; *hint && !found; hint++) {
        char *way = snd_device_name_get_hint(*hint, "IOID");
        char *pcm = snd_device_name_get_hint(*hint, "NAME");
        char *shown = snd_device_name_get_hint(*hint, "DESC");
        const char *line = shown ? shown : pcm;
        size_t length = line ? strcspn(line, "\n") : 0;
        if (pcm && (!way || strcmp(way, "Input") == 0) && length == strlen(wanted) && memcmp(line, wanted, length) == 0) {
            // The bare device takes only its own formats; `plughw` is the same one with conversions.
            if (asprintf(&found, "%s%s", strncmp(pcm, "hw:", 3) == 0 ? "plug" : "", pcm) < 0) found = nullptr;
        }
        free(way);
        free(pcm);
        free(shown);
    }
    snd_device_name_free_hint(hints);
    return found;
}

static int mic_start(snd_pcm_t *pcm, uint32_t *rate) {
    snd_pcm_hw_params_t *params;
    snd_pcm_hw_params_alloca(&params);
    unsigned near_rate = RATE, buffer = BUFFER_US, period = PERIOD_US;
    int err = snd_pcm_hw_params_any(pcm, params);
    if (err >= 0) err = snd_pcm_hw_params_set_access(pcm, params, SND_PCM_ACCESS_RW_INTERLEAVED);
    if (err >= 0) err = snd_pcm_hw_params_set_format(pcm, params, SND_PCM_FORMAT_FLOAT);
    if (err >= 0) err = snd_pcm_hw_params_set_channels(pcm, params, 1);
    if (err >= 0) err = snd_pcm_hw_params_set_rate_near(pcm, params, &near_rate, nullptr);
    if (err >= 0) err = snd_pcm_hw_params_set_buffer_time_near(pcm, params, &buffer, nullptr);
    if (err >= 0) err = snd_pcm_hw_params_set_period_time_near(pcm, params, &period, nullptr);
    if (err >= 0) err = snd_pcm_hw_params(pcm, params);
    if (err >= 0) err = snd_pcm_start(pcm);
    *rate = near_rate;
    return err;
}

static int mic_open(const char *name, snd_pcm_t **pcm, uint32_t *rate) {
    char *device = *name ? find_named(name) : strdup("default");
    if (!device) return -ENODEV;
    int err = snd_pcm_open(pcm, device, SND_PCM_STREAM_CAPTURE, SND_PCM_NONBLOCK);
    free(device);
    if (err < 0) return err;
    err = mic_start(*pcm, rate);
    if (err < 0) snd_pcm_close(*pcm);
    return err;
}

// Fills the ring until the app closes the microphone or it fails.
static int mic_fill(mic_t *mic, snd_pcm_t *pcm) {
    int err = 0;
    pthread_mutex_lock(&mic->lock);
    while (!mic->closing && err >= 0) {
        if (mic->count == mic->room) {
            pthread_cond_wait(&mic->changed, &mic->lock);
            continue;
        }
        size_t end = (mic->at + mic->count) % mic->room;
        size_t space = end < mic->at ? mic->at - end : mic->room - end;
        // The app only takes samples away, so this stretch stays free without the lock.
        pthread_mutex_unlock(&mic->lock);
        bool lost = false;
        snd_pcm_sframes_t frames = snd_pcm_readi(pcm, mic->ring + end, space);
        if (frames <= 0) {
            err = frames == 0 || frames == -EAGAIN ? snd_pcm_wait(pcm, 100) : (int)frames;
            if (err < 0) {
                // Audio was lost because nobody read for longer than the buffer, or the computer slept.
                err = snd_pcm_recover(pcm, err, 1);
                if (err >= 0) err = snd_pcm_start(pcm);
                lost = err >= 0;
            }
        }
        pthread_mutex_lock(&mic->lock);
        mic->gaps += lost;
        if (frames > 0) {
            mic->count += (size_t)frames;
            pthread_cond_broadcast(&mic->changed);
        }
    }
    pthread_mutex_unlock(&mic->lock);
    return err;
}

static void *mic_run(void *argument) {
    mic_t *mic = argument;
    snd_pcm_t *pcm;
    uint32_t rate;
    int err = mic_open(mic->name, &pcm, &rate);
    if (err >= 0) {
        size_t room = (size_t)rate * BUFFER_US / 1000000;
        float *ring = malloc(room * sizeof *ring);
        pthread_mutex_lock(&mic->lock);
        mic->ring = ring;
        mic->room = room;
        mic->rate = rate;
        mic->open = ring != nullptr;
        pthread_cond_broadcast(&mic->changed);
        pthread_mutex_unlock(&mic->lock);
        err = ring ? mic_fill(mic, pcm) : -ENOMEM;
        pthread_mutex_lock(&mic->lock);
        // The app hears of a failure before the closing, which can get stuck too.
        mic->err = err;
        pthread_cond_broadcast(&mic->changed);
        pthread_mutex_unlock(&mic->lock);
        snd_pcm_close(pcm);
    }
    pthread_mutex_lock(&mic->lock);
    mic->err = err;
    mic->done = true;
    bool left = mic->left;
    pthread_cond_broadcast(&mic->changed);
    pthread_mutex_unlock(&mic->lock);
    if (left) {
        mic_free(mic);
        atomic_fetch_sub(&stuck, 1);
    }
    return nullptr;
}

static struct timespec after_ms(uint32_t ms) {
    struct timespec at;
    clock_gettime(CLOCK_MONOTONIC, &at);
    at.tv_sec += ms / 1000;
    at.tv_nsec += (long)(ms % 1000) * 1000000;
    if (at.tv_nsec >= 1000000000) {
        at.tv_sec++;
        at.tv_nsec -= 1000000000;
    }
    return at;
}

// Closes it, waiting only so long: a hardware device can be opened again only once it is closed.
static void mic_leave(mic_t *mic, uint32_t patience) {
    struct timespec end = after_ms(patience);
    pthread_mutex_lock(&mic->lock);
    mic->closing = true;
    pthread_cond_broadcast(&mic->changed);
    while (!mic->done && pthread_cond_timedwait(&mic->changed, &mic->lock, &end) == 0) {}
    bool done = mic->done;
    mic->left = !done;
    if (!done) atomic_fetch_add(&stuck, 1);
    pthread_mutex_unlock(&mic->lock);
    if (done) mic_free(mic);
}

// Opens the microphone listed as `name`, or the default one without a name; `handle` is set only on success.
int32_t thalvi_mic_open(const char *name, size_t length, uint64_t *handle, uint32_t *rate) {
    // Each of them may still wake up and end.
    if (atomic_load(&stuck) >= MAX_STUCK) return -ETIMEDOUT;
    mic_t *mic = calloc(1, sizeof *mic);
    if (!mic) return -ENOMEM;
    mic->name = strndup(name, length);
    pthread_condattr_t clock;
    pthread_condattr_init(&clock);
    pthread_condattr_setclock(&clock, CLOCK_MONOTONIC);
    pthread_cond_init(&mic->changed, &clock);
    pthread_condattr_destroy(&clock);
    pthread_mutex_init(&mic->lock, nullptr);
    snd_lib_error_set_handler(quiet);

    // The app's signals are for its own threads.
    sigset_t all, before;
    pthread_t thread;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int err = mic->name ? -pthread_create(&thread, nullptr, mic_run, mic) : -ENOMEM;
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (err < 0) {
        mic_free(mic);
        return err;
    }
    pthread_detach(thread);

    struct timespec end = after_ms(PATIENCE_MS);
    pthread_mutex_lock(&mic->lock);
    while (!mic->open && !mic->done && pthread_cond_timedwait(&mic->changed, &mic->lock, &end) == 0) {}
    bool open = mic->open;
    err = mic->done ? mic->err : -ETIMEDOUT;
    *rate = mic->rate;
    pthread_mutex_unlock(&mic->lock);
    if (!open) {
        mic_leave(mic, 0);
        return err;
    }
    *handle = (uint64_t)(uintptr_t)mic;
    return 0;
}

// Waits up to `timeout_ms` for audio and copies out what is there. `got` is 0 when none arrived.
int32_t thalvi_mic_read(uint64_t handle, float *out, size_t cap, uint32_t timeout_ms, uint64_t *got) {
    mic_t *mic = (mic_t *)(uintptr_t)handle;
    struct timespec end = after_ms(timeout_ms);
    pthread_mutex_lock(&mic->lock);
    while (mic->count == 0 && mic->err >= 0 && pthread_cond_timedwait(&mic->changed, &mic->lock, &end) == 0) {}
    size_t count = mic->count < cap ? mic->count : cap;
    size_t first = count < mic->room - mic->at ? count : mic->room - mic->at;
    memcpy(out, mic->ring + mic->at, first * sizeof *out);
    memcpy(out + first, mic->ring, (count - first) * sizeof *out);
    mic->at = (mic->at + count) % mic->room;
    mic->count -= count;
    int err = count > 0 ? 0 : mic->err;
    if (count > 0) pthread_cond_broadcast(&mic->changed);
    pthread_mutex_unlock(&mic->lock);
    *got = count;
    return err < 0 ? err : 0;
}

// How often audio was lost since the last call.
uint32_t thalvi_mic_gaps(uint64_t handle) {
    mic_t *mic = (mic_t *)(uintptr_t)handle;
    pthread_mutex_lock(&mic->lock);
    uint32_t gaps = mic->gaps;
    mic->gaps = 0;
    pthread_mutex_unlock(&mic->lock);
    return gaps;
}

// Writes the name the open device was asked for and returns its length: none for the default one, which the sound system
// may change at any time.
uint64_t thalvi_mic_name(uint64_t handle, char *out, size_t room) {
    const mic_t *mic = (const mic_t *)(uintptr_t)handle;
    size_t length = strlen(mic->name);
    if (length > room) return 0;
    memcpy(out, mic->name, length);
    return length;
}

void thalvi_mic_close(uint64_t handle) {
    mic_leave((mic_t *)(uintptr_t)handle, PATIENCE_MS);
}
