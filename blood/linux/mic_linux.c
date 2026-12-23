// The default microphone through ALSA, as mono 32-bit float. PipeWire and PulseAudio both answer to
// ALSA's `default`. Every call for one microphone comes from the thread that opened it, and every
// failure is a negative errno.
#include <alsa/asoundlib.h>
#include <stdint.h>
#include <time.h>

enum { RATE = 48000 };
// Audio waits here while a speech session opens.
enum { BUFFER_US = 2000000, PERIOD_US = 10000 };

// alsa-lib writes its own lines to stderr otherwise; the app reports the returned code.
static void quiet(const char *file, int line, const char *function, int err, const char *format, ...) {
    (void)file, (void)line, (void)function, (void)err, (void)format;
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

// Opens the default microphone; `handle` is set only on success.
int32_t thalvi_mic_open(uint64_t *handle, uint32_t *rate) {
    snd_pcm_t *pcm;
    snd_lib_error_set_handler(quiet);
    int err = snd_pcm_open(&pcm, "default", SND_PCM_STREAM_CAPTURE, SND_PCM_NONBLOCK);
    if (err < 0) return err;
    err = mic_start(pcm, rate);
    if (err < 0) {
        snd_pcm_close(pcm);
        return err;
    }
    *handle = (uint64_t)(uintptr_t)pcm;
    return 0;
}

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// Waits up to `timeout_ms` for audio and copies out what is there. `got` is 0 when none arrived.
int32_t thalvi_mic_read(uint64_t handle, float *out, size_t cap, uint32_t timeout_ms, uint64_t *got) {
    snd_pcm_t *pcm = (snd_pcm_t *)(uintptr_t)handle;
    int64_t deadline = now_ms() + timeout_ms;
    *got = 0;
    // Waking does not prove there is audio, so only the deadline ends the wait.
    for (;;) {
        snd_pcm_sframes_t frames = snd_pcm_readi(pcm, out, cap);
        if (frames > 0) {
            *got = (uint64_t)frames;
            return 0;
        }
        int64_t left = deadline - now_ms();
        if (left <= 0 && (frames == 0 || frames == -EAGAIN)) return 0;
        int err = frames == 0 || frames == -EAGAIN ? snd_pcm_wait(pcm, (int)left) : (int)frames;
        if (err >= 0) continue;
        // Audio was lost because nobody read for longer than the buffer, or the computer slept.
        err = snd_pcm_recover(pcm, err, 1);
        if (err >= 0) err = snd_pcm_start(pcm);
        if (err < 0) return err;
    }
}

void thalvi_mic_close(uint64_t handle) {
    snd_pcm_close((snd_pcm_t *)(uintptr_t)handle);
}
