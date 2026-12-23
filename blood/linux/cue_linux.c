// Short sounds on ALSA's default output, played in the background.
#include <alsa/asoundlib.h>
#include <stdint.h>

static snd_pcm_t *output;

// Plays 16-bit mono `pcm` and returns at once; a sound still playing is cut short.
int32_t thalvi_cue_play(const int16_t *pcm, size_t count, uint32_t rate) {
    if (output) snd_pcm_close(output);
    output = nullptr;
    // Opened anew for each sound, so it always goes to the output that is the default now.
    int err = snd_pcm_open(&output, "default", SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK);
    if (err < 0) {
        output = nullptr;
        return err;
    }
    // A buffer of a second holds every sound whole, so nobody has to refill it.
    err = snd_pcm_set_params(output, SND_PCM_FORMAT_S16, SND_PCM_ACCESS_RW_INTERLEAVED, 1, rate, 1, 1000000);
    if (err >= 0) err = (int)snd_pcm_writei(output, pcm, count);
    // Below its start threshold the device waits for more.
    if (err >= 0 && snd_pcm_state(output) == SND_PCM_STATE_PREPARED) err = snd_pcm_start(output);
    return err < 0 ? err : 0;
}
