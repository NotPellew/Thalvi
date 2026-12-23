// Short sounds on the default output, played in the background.
#include <windows.h>
#include <mmsystem.h>
#include <stdint.h>
#include <string.h>

static HWAVEOUT output;
static WAVEHDR header;
static int16_t samples[96000];

// Plays 16-bit mono `pcm` and returns at once; a sound still playing is cut short.
int32_t thalvi_cue_play(const int16_t *pcm, size_t count, uint32_t rate) {
    if (output) {
        waveOutReset(output);
        waveOutUnprepareHeader(output, &header, sizeof header);
        waveOutClose(output);
        output = nullptr;
    }
    if (count > ARRAYSIZE(samples)) return 1;
    WAVEFORMATEX format = {
        .wFormatTag = WAVE_FORMAT_PCM, .nChannels = 1, .nSamplesPerSec = rate, .nAvgBytesPerSec = 2 * rate, .nBlockAlign = 2, .wBitsPerSample = 16};
    // Opened anew for each sound, so it always goes to the output that is the default now.
    if (waveOutOpen(&output, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) != MMSYSERR_NOERROR) {
        output = nullptr;
        return 1;
    }
    memcpy(samples, pcm, count * sizeof *pcm);
    header = (WAVEHDR){.lpData = (char *)samples, .dwBufferLength = (DWORD)(count * sizeof *pcm)};
    if (waveOutPrepareHeader(output, &header, sizeof header) != MMSYSERR_NOERROR) return 1;
    return waveOutWrite(output, &header, sizeof header) == MMSYSERR_NOERROR ? 0 : 1;
}
