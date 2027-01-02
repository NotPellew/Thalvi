// The overlay's window: on top of everything and never focused. Clicks pass through it unless it has a button; then
// they pass only where nothing is drawn. Every call comes from one thread.
#include <windows.h>
#include <shellscalingapi.h>
#include <stdint.h>

static struct {
    HWND window;
    HDC dc;
    HBITMAP bitmap;
    uint8_t *pixels;  // Premultiplied BGRA, top row first.
    SIZE size;
    RECT area;  // Of the monitor in use, without the taskbar.
    RECT button;  // In the picture's pixels; empty when there is none.
    bool clicked;
    bool visible;
} overlay;

static LRESULT CALLBACK on_message(HWND window, UINT message, WPARAM word, LPARAM place) {
    if (message == WM_MOUSEACTIVATE) return MA_NOACTIVATE;
    if (message == WM_LBUTTONDOWN) {
        const POINT at = {(short)LOWORD(place), (short)HIWORD(place)};
        if (PtInRect(&overlay.button, at)) overlay.clicked = true;
        return 0;
    }
    return DefWindowProcW(window, message, word, place);
}

static bool create_window(void) {
    const WNDCLASSW class = {
        .lpfnWndProc = on_message, .hInstance = GetModuleHandleW(nullptr), .hCursor = LoadCursorW(nullptr, IDC_ARROW),
        .lpszClassName = L"ThalviBloodOverlay"};
    RegisterClassW(&class);
    overlay.dc = CreateCompatibleDC(nullptr);
    overlay.window = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, class.lpszClassName,
        L"Thalvi", WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, class.hInstance, nullptr);
    return overlay.dc && overlay.window;
}

// Picks the monitor under the pointer and returns its scale in percent, or 0 when there can be no overlay.
uint32_t thalvi_overlay_place(void) {
    // So that Windows takes real pixels and does not stretch them.
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    if (!overlay.window && !create_window()) return 0;
    POINT pointer = {};
    GetCursorPos(&pointer);
    HMONITOR monitor = MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST);
    MONITORINFO info = {.cbSize = sizeof info};
    UINT dpi = 0, unused = 0;
    if (!GetMonitorInfoW(monitor, &info) || FAILED(GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &dpi, &unused))) return 0;
    overlay.area = info.rcWork;
    return dpi * 100 / 96;
}

static bool resize(LONG width, LONG height) {
    if (overlay.bitmap && overlay.size.cx == width && overlay.size.cy == height) return true;
    const BITMAPINFO info = {.bmiHeader = {.biSize = sizeof info.bmiHeader, .biWidth = width, .biHeight = -height,
        .biPlanes = 1, .biBitCount = 32, .biCompression = BI_RGB}};
    void *pixels = nullptr;
    HBITMAP bitmap = CreateDIBSection(overlay.dc, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
    if (!bitmap) return false;
    SelectObject(overlay.dc, bitmap);
    if (overlay.bitmap) DeleteObject(overlay.bitmap);
    overlay.bitmap = bitmap;
    overlay.pixels = pixels;
    overlay.size = (SIZE){width, height};
    return true;
}

// Windows calls a window hung when nobody reads its messages.
static void read_messages(void) {
    MSG message;
    while (PeekMessageW(&message, overlay.window, 0, 0, PM_REMOVE)) DispatchMessageW(&message);
}

// Shows premultiplied RGBA pixels at the top of the monitor `thalvi_overlay_place` picked. Negative on failure.
int32_t thalvi_overlay_show(uint32_t width, uint32_t height, const uint8_t *rgba, size_t length) {
    if (!overlay.window || length != (size_t)width * height * 4 || !resize((LONG)width, (LONG)height)) return -1;
    for (size_t i = 0; i < length; i += 4) {
        overlay.pixels[i] = rgba[i + 2];
        overlay.pixels[i + 1] = rgba[i + 1];
        overlay.pixels[i + 2] = rgba[i];
        overlay.pixels[i + 3] = rgba[i + 3];
    }
    POINT at = {overlay.area.left + (overlay.area.right - overlay.area.left - overlay.size.cx) / 2, overlay.area.top};
    POINT origin = {};
    BLENDFUNCTION blend = {.BlendOp = AC_SRC_OVER, .SourceConstantAlpha = 255, .AlphaFormat = AC_SRC_ALPHA};
    if (!UpdateLayeredWindow(overlay.window, nullptr, &at, &overlay.size, overlay.dc, &origin, 0, &blend, ULW_ALPHA)) return -1;
    if (!overlay.visible) {
        // Windows can leave a hidden topmost window behind others after a lock or sleep, so ask again.
        overlay.visible = SetWindowPos(overlay.window, HWND_TOPMOST, 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
    }
    read_messages();
    return overlay.visible ? 0 : -1;
}

int32_t thalvi_overlay_dark(void) {
    DWORD light = 1, size = sizeof light;
    RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", L"AppsUseLightTheme",
                 RRF_RT_REG_DWORD, nullptr, &light, &size);
    return light == 0;
}

int32_t thalvi_overlay_clickable(void) { return 1; }

void thalvi_overlay_button(uint32_t x, uint32_t y, uint32_t width, uint32_t height) {
    if (!overlay.window) return;
    const bool had = !IsRectEmpty(&overlay.button);
    overlay.button = (RECT){(LONG)x, (LONG)y, (LONG)(x + width), (LONG)(y + height)};
    const bool has = !IsRectEmpty(&overlay.button);
    if (!has) overlay.clicked = false;
    if (has == had) return;
    const LONG_PTR style = GetWindowLongPtrW(overlay.window, GWL_EXSTYLE);
    SetWindowLongPtrW(overlay.window, GWL_EXSTYLE, has ? style & ~(LONG_PTR)WS_EX_TRANSPARENT : style | WS_EX_TRANSPARENT);
}

int32_t thalvi_overlay_clicked(void) {
    if (overlay.window) read_messages();
    const bool clicked = overlay.clicked;
    overlay.clicked = false;
    return clicked;
}

void thalvi_overlay_hide(void) {
    if (overlay.window) ShowWindow(overlay.window, SW_HIDE);
    thalvi_overlay_button(0, 0, 0, 0);
    overlay.visible = false;
}
