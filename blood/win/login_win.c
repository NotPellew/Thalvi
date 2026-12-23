// The login entry: a value of the user's `Run` key, and Windows' own switch for it beside that.
#include <windows.h>
#include <stdint.h>

// Not "Thalvi", which is the released app's entry. The uninstaller in `package/win/thalvi.nsi` removes it too.
static const wchar_t NAME[] = L"Thalvi in Blood";
static const wchar_t RUN[] = L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
static const wchar_t APPROVED[] = L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

static int32_t failed(LSTATUS status) { return -(int32_t)status; }

// Whether the user turned the entry off in Task Manager or Windows' settings: bit 0 of the first byte says so.
int32_t thalvi_login_turned_off(void) {
    BYTE value[64];
    DWORD size = sizeof value;
    LSTATUS status = RegGetValueW(HKEY_CURRENT_USER, APPROVED, NAME, RRF_RT_REG_BINARY, nullptr, value, &size);
    return status == ERROR_SUCCESS && size > 0 && (value[0] & 1);
}

// 1 when Windows will start the app at login, 0 when not, negative when it does not tell.
int32_t thalvi_login_enabled(void) {
    LSTATUS status = RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, nullptr, nullptr, nullptr);
    if (status == ERROR_FILE_NOT_FOUND) return 0;
    return status == ERROR_SUCCESS ? !thalvi_login_turned_off() : failed(status);
}

// Has `program` start at login, even when the user had turned that off in Windows. Negative on failure.
int32_t thalvi_login_enable(const char *program, size_t length) {
    static const BYTE ON[12] = {2};
    wchar_t path[1024], command[1100];
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, program, (int)length, path, ARRAYSIZE(path) - 1);
    if (units <= 0) return failed(ERROR_INVALID_NAME);
    path[units] = 0;
    for (int i = 0; i < units; i++)
        if (path[i] == L'/') path[i] = L'\\';
    // Quoted, because the folder's name has spaces.
    int size = wsprintfW(command, L"\"%s\" --login", path);
    LSTATUS status = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ, command, (DWORD)(size + 1) * sizeof *command);
    if (status == ERROR_SUCCESS && thalvi_login_turned_off()) status = RegSetKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME, REG_BINARY, ON, sizeof ON);
    return status == ERROR_SUCCESS ? 0 : failed(status);
}

int32_t thalvi_login_disable(void) {
    LSTATUS status = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
    return status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND ? 0 : failed(status);
}

// Whether this session would never run the entry; Windows always does.
int32_t thalvi_login_unavailable(void) {
    return 0;
}
