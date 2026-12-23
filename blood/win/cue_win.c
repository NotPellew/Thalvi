// Short sounds on the default output. They play from a thread of their own, because opening the output can
// take a third of a second.
#include <windows.h>
#include <mmsystem.h>
#include <stdint.h>
#include <string.h>

enum { ROOM = 96000 };

// The sound to play next.
static struct {
    int16_t samples[ROOM];
    size_t count;
    uint32_t rate;
    ULONGLONG ends;  // When the sound asked for last is over; 0 until it starts.
    uint32_t asked;
} next;
static SRWLOCK lock = SRWLOCK_INIT;
static HANDLE wanted;

static DWORD WINAPI play(void *) {
    static int16_t samples[ROOM];
    HWAVEOUT output = nullptr;
    WAVEHDR header;
    while (WaitForSingleObject(wanted, INFINITE) == WAIT_OBJECT_0) {
        // A sound still playing is cut short.
        if (output) {
            waveOutReset(output);
            waveOutUnprepareHeader(output, &header, sizeof header);
            waveOutClose(output);
        }
        AcquireSRWLockExclusive(&lock);
        DWORD size = (DWORD)(next.count * sizeof *samples), rate = next.rate, asked = next.asked;
        memcpy(samples, next.samples, size);
        ReleaseSRWLockExclusive(&lock);
        WAVEFORMATEX format = {
            .wFormatTag = WAVE_FORMAT_PCM, .nChannels = 1, .nSamplesPerSec = rate, .nAvgBytesPerSec = 2 * rate, .nBlockAlign = 2, .wBitsPerSample = 16};
        // Opened anew for each sound, so it always goes to the output that is the default now.
        if (waveOutOpen(&output, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) != MMSYSERR_NOERROR) {
            output = nullptr;
            size = 0;
        }
        header = (WAVEHDR){.lpData = (char *)samples, .dwBufferLength = size};
        if (output && waveOutPrepareHeader(output, &header, sizeof header) == MMSYSERR_NOERROR) waveOutWrite(output, &header, sizeof header);
        AcquireSRWLockExclusive(&lock);
        if (next.asked == asked) next.ends = GetTickCount64() + size * 1000ULL / format.nAvgBytesPerSec;
        ReleaseSRWLockExclusive(&lock);
    }
    return 0;
}

// Plays 16-bit mono `pcm` and returns at once. Nonzero when that is impossible.
int32_t thalvi_cue_play(const int16_t *pcm, size_t count, uint32_t rate) {
    if (count > ROOM) return 1;
    if (!wanted) {
        wanted = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        HANDLE thread = wanted ? CreateThread(nullptr, 0, play, nullptr, 0, nullptr) : nullptr;
        if (!thread) {
            if (wanted) CloseHandle(wanted);
            wanted = nullptr;
            return 1;
        }
        CloseHandle(thread);
    }
    AcquireSRWLockExclusive(&lock);
    memcpy(next.samples, pcm, count * sizeof *pcm);
    next.count = count;
    next.rate = rate;
    next.ends = 0;
    next.asked++;
    ReleaseSRWLockExclusive(&lock);
    return SetEvent(wanted) ? 0 : 1;
}

// How many milliseconds the last sound goes on; negative once it is over, and INT32_MAX before it starts.
int32_t thalvi_cue_left(void) {
    AcquireSRWLockShared(&lock);
    int64_t left = next.ends ? (int64_t)(next.ends - GetTickCount64()) : INT32_MAX;
    if (!next.asked) left = INT32_MIN;
    ReleaseSRWLockShared(&lock);
    return left < INT32_MIN ? INT32_MIN : (int32_t)left;
}
