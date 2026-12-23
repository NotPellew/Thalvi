// The default microphone through WASAPI, in shared mode, as mono 32-bit float at the device's rate.
// Every call for one microphone comes from the thread that opened it.
#include <windows.h>
#include <objbase.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <mmreg.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// The SDK declares these for C but no import library defines all of them.
static const GUID ID_DEVICE_ENUMERATOR = {0xBCDE0395, 0xE52F, 0x467C, {0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E}};
static const GUID ID_IDEVICE_ENUMERATOR = {0xA95664D2, 0x9614, 0x4F35, {0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6}};
static const GUID ID_IAUDIO_CLIENT = {0x1CB9AD4C, 0xDBFA, 0x4C32, {0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2}};
static const GUID ID_IAUDIO_CAPTURE = {0xC8ADBD64, 0xE71E, 0x48A0, {0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17}};

// Two seconds, the most shared mode allows, in 100 ns units: audio waits here while a speech
// session opens.
#define BUFFER_TIME 20000000

typedef struct {
    IAudioClient *client;
    IAudioCaptureClient *capture;
    HANDLE ready;
    bool com;
} mic_t;

static void mic_free(mic_t *mic) {
    if (mic->client) IAudioClient_Stop(mic->client);
    if (mic->capture) IAudioCaptureClient_Release(mic->capture);
    if (mic->client) IAudioClient_Release(mic->client);
    if (mic->ready) CloseHandle(mic->ready);
    if (mic->com) CoUninitialize();
    free(mic);
}

static HRESULT mic_start(mic_t *mic, uint32_t *rate) {
    IMMDeviceEnumerator *devices = nullptr;
    IMMDevice *device = nullptr;
    WAVEFORMATEX *mix = nullptr;
    HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(hr)) return hr;
    mic->com = true;
    hr = CoCreateInstance(&ID_DEVICE_ENUMERATOR, nullptr, CLSCTX_ALL, &ID_IDEVICE_ENUMERATOR, (void **)&devices);
    if (SUCCEEDED(hr)) hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(devices, eCapture, eConsole, &device);
    if (SUCCEEDED(hr)) hr = IMMDevice_Activate(device, &ID_IAUDIO_CLIENT, CLSCTX_ALL, nullptr, (void **)&mic->client);
    if (SUCCEEDED(hr)) hr = IAudioClient_GetMixFormat(mic->client, &mix);
    if (SUCCEEDED(hr)) {
        WAVEFORMATEX mono = {
            .wFormatTag = WAVE_FORMAT_IEEE_FLOAT,
            .nChannels = 1,
            .nSamplesPerSec = mix->nSamplesPerSec,
            .nAvgBytesPerSec = mix->nSamplesPerSec * sizeof(float),
            .nBlockAlign = sizeof(float),
            .wBitsPerSample = 32,
        };
        *rate = mix->nSamplesPerSec;
        hr = IAudioClient_Initialize(mic->client, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_TIME, 0, &mono, nullptr);
    }
    if (SUCCEEDED(hr)) {
        mic->ready = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        hr = mic->ready ? IAudioClient_SetEventHandle(mic->client, mic->ready) : HRESULT_FROM_WIN32(GetLastError());
    }
    if (SUCCEEDED(hr)) hr = IAudioClient_GetService(mic->client, &ID_IAUDIO_CAPTURE, (void **)&mic->capture);
    if (SUCCEEDED(hr)) hr = IAudioClient_Start(mic->client);
    if (mix) CoTaskMemFree(mix);
    if (device) IMMDevice_Release(device);
    if (devices) IMMDeviceEnumerator_Release(devices);
    return hr;
}

// Opens the default microphone. Returns an HRESULT; `handle` is set only on success.
int32_t thalvi_mic_open(uint64_t *handle, uint32_t *rate) {
    mic_t *mic = calloc(1, sizeof *mic);
    if (!mic) return E_OUTOFMEMORY;
    HRESULT hr = mic_start(mic, rate);
    if (FAILED(hr)) {
        mic_free(mic);
        return hr;
    }
    *handle = (uint64_t)(uintptr_t)mic;
    return S_OK;
}

// Waits up to `timeout_ms` for one packet and copies it out. `got` is 0 when none arrived.
int32_t thalvi_mic_read(uint64_t handle, float *out, size_t cap, uint32_t timeout_ms, uint64_t *got) {
    mic_t *mic = (mic_t *)(uintptr_t)handle;
    BYTE *data;
    UINT32 frames = 0;
    DWORD flags = 0;
    *got = 0;
    ULONGLONG deadline = GetTickCount64() + timeout_ms;
    HRESULT hr;
    // The event can still be set for a packet an earlier call already took, so waking proves nothing.
    while ((hr = IAudioCaptureClient_GetBuffer(mic->capture, &data, &frames, &flags, nullptr, nullptr)) == AUDCLNT_S_BUFFER_EMPTY) {
        ULONGLONG now = GetTickCount64();
        if (now >= deadline) return S_OK;
        if (WaitForSingleObject(mic->ready, (DWORD)(deadline - now)) == WAIT_FAILED) return HRESULT_FROM_WIN32(GetLastError());
    }
    if (FAILED(hr)) return hr;
    if (frames > cap) {
        IAudioCaptureClient_ReleaseBuffer(mic->capture, 0);
        return HRESULT_FROM_WIN32(ERROR_INSUFFICIENT_BUFFER);
    }
    if (flags & AUDCLNT_BUFFERFLAGS_SILENT) {
        memset(out, 0, frames * sizeof(float));
    } else {
        memcpy(out, data, frames * sizeof(float));
    }
    *got = frames;
    return IAudioCaptureClient_ReleaseBuffer(mic->capture, frames);
}

void thalvi_mic_close(uint64_t handle) {
    mic_free((mic_t *)(uintptr_t)handle);
}
