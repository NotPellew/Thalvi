#include <windows.h>
#include <stdlib.h>
#include <string.h>
#include "../onnx/library.h"

wchar_t *thalvi_onnx_path(const char *path, size_t length) {
    if (!length || length > 32767 || memchr(path, 0, length)) return nullptr;
    int room = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, (int)length, nullptr, 0);
    wchar_t *wide = room ? calloc((size_t)room + 1, sizeof *wide) : nullptr;
    if (!wide) return nullptr;
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, (int)length, wide, room);
    // LoadLibraryExW only takes a full path with backslashes for what it is.
    for (wchar_t *c = wide; *c; ++c)
        if (*c == L'/') *c = L'\\';
    return wide;
}

void *thalvi_onnx_symbol(const char *file, const char *name) {
    wchar_t *path = thalvi_onnx_path(file, strlen(file));
    if (!path) return nullptr;
    // Its own folder and the system's are the only places its dependencies may come from.
    HMODULE library = LoadLibraryExW(path, nullptr, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    free(path);
    return library ? (void *)GetProcAddress(library, name) : nullptr;
}

void *thalvi_vulkan_symbol(const char *name) {
    HMODULE library = LoadLibraryExW(L"vulkan-1.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    return library ? (void *)GetProcAddress(library, name) : nullptr;
}

void thalvi_onnx_trim(void) {}

double thalvi_seconds(void) {
    LARGE_INTEGER now, second;
    QueryPerformanceCounter(&now);
    QueryPerformanceFrequency(&second);
    return (double)now.QuadPart / (double)second.QuadPart;
}
