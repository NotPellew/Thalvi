// What the settings window asks of Windows. Every call comes from the window's own thread.
#include <windows.h>
#include <objbase.h>
#include <mmdeviceapi.h>
#include <propsys.h>
#include <shellapi.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// The SDK declares these for C but no import library defines all of them.
static const GUID ID_DEVICE_ENUMERATOR = {0xBCDE0395, 0xE52F, 0x467C, {0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E}};
static const GUID ID_IDEVICE_ENUMERATOR = {0xA95664D2, 0x9614, 0x4F35, {0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6}};
static const PROPERTYKEY FRIENDLY_NAME = {{0xA45C254E, 0xDF1C, 0x4EFD, {0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0}}, 14};

int32_t thalvi_settings_dark(void) {
    DWORD light = 1, size = sizeof light;
    RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", L"AppsUseLightTheme",
                 RRF_RT_REG_DWORD, nullptr, &light, &size);
    return light == 0;
}

static int64_t list_microphones(uint8_t *out, uint64_t room) {
    IMMDeviceEnumerator *devices = nullptr;
    IMMDeviceCollection *list = nullptr;
    UINT count = 0;
    uint64_t used = 0;
    HRESULT hr = CoCreateInstance(&ID_DEVICE_ENUMERATOR, nullptr, CLSCTX_ALL, &ID_IDEVICE_ENUMERATOR, (void **)&devices);
    if (SUCCEEDED(hr)) hr = IMMDeviceEnumerator_EnumAudioEndpoints(devices, eCapture, DEVICE_STATE_ACTIVE, &list);
    if (SUCCEEDED(hr)) hr = IMMDeviceCollection_GetCount(list, &count);
    for (UINT i = 0; SUCCEEDED(hr) && i < count; i++) {
        IMMDevice *device = nullptr;
        IPropertyStore *properties = nullptr;
        PROPVARIANT name;
        PropVariantInit(&name);
        if (SUCCEEDED(IMMDeviceCollection_Item(list, i, &device)) && SUCCEEDED(IMMDevice_OpenPropertyStore(device, STGM_READ, &properties)) &&
            SUCCEEDED(IPropertyStore_GetValue(properties, &FRIENDLY_NAME, &name)) && name.vt == VT_LPWSTR && used + 1 < room) {
            int n = WideCharToMultiByte(CP_UTF8, 0, name.pwszVal, lstrlenW(name.pwszVal), (char *)out + used, (int)(room - used - 1), nullptr, nullptr);
            if (n > 0) {
                used += (uint64_t)n;
                out[used++] = '\n';
            }
        }
        PropVariantClear(&name);
        if (properties) IPropertyStore_Release(properties);
        if (device) IMMDevice_Release(device);
    }
    if (list) IMMDeviceCollection_Release(list);
    if (devices) IMMDeviceEnumerator_Release(devices);
    return FAILED(hr) ? hr : (int64_t)used;
}

int64_t thalvi_settings_microphones(uint8_t *out, uint64_t room) {
    HRESULT com = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    int64_t n = list_microphones(out, room);
    if (SUCCEEDED(com)) CoUninitialize();
    return n;
}

int32_t thalvi_settings_open_folder(const uint8_t *path, uint64_t len) {
    wchar_t wide[1024];
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, (const char *)path, (int)len, wide, 1023);
    if (n <= 0) return -1;
    wide[n] = 0;
    for (int i = 0; i < n; i++)
        if (wide[i] == L'/') wide[i] = L'\\';
    return (INT_PTR)ShellExecuteW(nullptr, L"explore", wide, nullptr, nullptr, SW_SHOWNORMAL) > 32 ? 0 : -1;
}

static HHOOK hook;
static uint32_t pressed;

static bool is_modifier(DWORD vk) {
    return (vk >= VK_LSHIFT && vk <= VK_RMENU) || vk == VK_LWIN || vk == VK_RWIN || vk == VK_SHIFT || vk == VK_CONTROL || vk == VK_MENU;
}

static LRESULT CALLBACK on_key(int code, WPARAM message, LPARAM param) {
    const KBDLLHOOKSTRUCT *key = (const KBDLLHOOKSTRUCT *)param;
    DWORD owner = 0;
    if (code != HC_ACTION || !GetWindowThreadProcessId(GetForegroundWindow(), &owner) || owner != GetCurrentProcessId())
        return CallNextHookEx(nullptr, code, message, param);
    bool down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    bool altgr = key->vkCode == VK_RMENU;
    if (is_modifier(key->vkCode) && !altgr) return CallNextHookEx(nullptr, code, message, param);
    if (down && !pressed) {
        pressed = key->scanCode | (key->flags & LLKHF_EXTENDED ? 0x100 : 0);
        // Windows reports AltGr as a left Ctrl it adds and then the right Alt; neither is a modifier the user holds.
        if (!altgr) {
            if (GetAsyncKeyState(VK_CONTROL) < 0) pressed |= 0x10000;
            if (GetAsyncKeyState(VK_SHIFT) < 0) pressed |= 0x20000;
            if (GetAsyncKeyState(VK_MENU) < 0) pressed |= 0x40000;
            if (GetAsyncKeyState(VK_LWIN) < 0 || GetAsyncKeyState(VK_RWIN) < 0) pressed |= 0x80000;
        }
    }
    return down ? 1 : CallNextHookEx(nullptr, code, message, param);
}

int32_t thalvi_settings_keys_start(void) {
    pressed = 0;
    if (!hook) hook = SetWindowsHookExW(WH_KEYBOARD_LL, on_key, GetModuleHandleW(nullptr), 0);
    return hook != nullptr;
}

uint32_t thalvi_settings_keys_next(void) {
    uint32_t key = pressed;
    pressed = 0;
    return key;
}

void thalvi_settings_keys_stop(void) {
    if (hook) UnhookWindowsHookEx(hook);
    hook = nullptr;
}
