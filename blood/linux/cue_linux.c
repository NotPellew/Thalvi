// Short sounds on ALSA's default output. They play on a thread of their own, because PipeWire's ALSA plugin
// waits forever for an output while the sound system is stuck, and a dictation must go on.
#include <alsa/asoundlib.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

// How long the output may still hold the end of a sound after its own length.
enum { TAIL_MS = 500 };

typedef struct {
    int16_t *pcm;  // Null when there is nothing to play.
    size_t count;
    uint32_t rate;
} sound_t;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t arrived = PTHREAD_COND_INITIALIZER;
static sound_t next;

static snd_pcm_t *start(const sound_t *sound) {
    snd_pcm_t *output;
    // Opened anew for each sound, so it always goes to the output that is the default now.
    if (snd_pcm_open(&output, "default", SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK) < 0) return nullptr;
    // A buffer of a second holds every sound whole, so nobody has to refill it.
    int err = snd_pcm_set_params(output, SND_PCM_FORMAT_S16, SND_PCM_ACCESS_RW_INTERLEAVED, 1, sound->rate, 1, 1000000);
    if (err >= 0) err = (int)snd_pcm_writei(output, sound->pcm, sound->count);
    // Below its start threshold the device waits for more.
    if (err >= 0 && snd_pcm_state(output) == SND_PCM_STATE_PREPARED) err = snd_pcm_start(output);
    if (err >= 0) return output;
    snd_pcm_close(output);
    return nullptr;
}

static void *play_all(void *) {
    pthread_mutex_lock(&lock);
    for (;;) {
        while (!next.pcm) pthread_cond_wait(&arrived, &lock);
        sound_t sound = next;
        next.pcm = nullptr;
        pthread_mutex_unlock(&lock);
        snd_pcm_t *output = start(&sound);
        free(sound.pcm);
        struct timespec end;
        clock_gettime(CLOCK_REALTIME, &end);
        uint64_t ms = sound.count * 1000 / sound.rate + TAIL_MS + (uint64_t)end.tv_nsec / 1000000;
        end.tv_sec += (time_t)(ms / 1000);
        end.tv_nsec = (long)(ms % 1000) * 1000000;
        pthread_mutex_lock(&lock);
        while (output && !next.pcm && pthread_cond_timedwait(&arrived, &lock, &end) == 0) {}
        if (!output) continue;
        pthread_mutex_unlock(&lock);
        snd_pcm_close(output);
        pthread_mutex_lock(&lock);
    }
}

// Plays 16-bit mono `pcm` and returns at once; a sound still playing is cut short.
int32_t thalvi_cue_play(const int16_t *pcm, size_t count, uint32_t rate) {
    static bool running;
    pthread_t thread;
    if (!running && pthread_create(&thread, nullptr, play_all, nullptr) != 0) return -1;
    running = true;
    int16_t *copy = malloc(count * sizeof *pcm);
    if (!copy) return -1;
    memcpy(copy, pcm, count * sizeof *pcm);
    pthread_mutex_lock(&lock);
    free(next.pcm);
    next = (sound_t){copy, count, rate};
    pthread_cond_signal(&arrived);
    pthread_mutex_unlock(&lock);
    return 0;
}
