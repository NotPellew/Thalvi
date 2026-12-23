// The login entry: a desktop file in the user's XDG autostart folder.
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

// Not "thalvi.desktop", which may be the released app's. `package/linux/uninstall` removes it too.
static const char NAME[] = "thalvi-blood.desktop";

// Writes the entry's path, and makes its folder when `make`. False when there is no home.
static bool entry_path(char *path, size_t room, bool make) {
    const char *config = getenv("XDG_CONFIG_HOME"), *home = getenv("HOME");
    int length;
    if (config && *config == '/') length = snprintf(path, room, "%s/autostart/", config);
    else if (home && *home) length = snprintf(path, room, "%s/.config/autostart/", home);
    else return false;
    if (length < 0 || (size_t)length + sizeof NAME > room) return false;
    for (char *slash = strchr(path + 1, '/'); make && slash; slash = strchr(slash + 1, '/')) {
        *slash = 0;
        mkdir(path, 0700);
        *slash = '/';
    }
    strcpy(path + length, NAME);
    return true;
}

// The system's own list turns nothing off here; whoever does not want the entry removes it.
int32_t thalvi_login_turned_off(void) {
    return 0;
}

// 1 when the entry is there, 0 when not, negative when nobody can tell.
int32_t thalvi_login_enabled(void) {
    char path[PATH_MAX];
    if (!entry_path(path, sizeof path, false)) return -ENOENT;
    if (access(path, F_OK) == 0) return 1;
    return errno == ENOENT || errno == ENOTDIR ? 0 : -errno;
}

// Has `program` start at login. Negative on failure.
int32_t thalvi_login_enable(const char *program, size_t length) {
    char path[PATH_MAX], next[PATH_MAX + 8];
    if (!entry_path(path, sizeof path, true)) return -ENOENT;
    snprintf(next, sizeof next, "%s.new", path);
    FILE *file = fopen(next, "w");
    if (!file) return -errno;
    fputs("[Desktop Entry]\nType=Application\nName=Thalvi in Blood\nIcon=thalvi-blood\nTerminal=false\nExec=\"", file);
    // What `Exec` reads specially gets a backslash, and the file wants each backslash doubled.
    for (size_t i = 0; i < length; i++) {
        if (program[i] == '\\') fputs("\\\\\\", file);
        else if (strchr("\"`$", program[i])) fputs("\\\\", file);
        else if (program[i] == '%') fputc('%', file);
        fputc(program[i], file);
    }
    fputs("\" --login\n", file);
    bool written = !ferror(file);
    if (fclose(file) != 0 || !written || rename(next, path) != 0) {
        int error = errno;
        unlink(next);
        return error ? -error : -EIO;
    }
    return 0;
}

int32_t thalvi_login_disable(void) {
    char path[PATH_MAX];
    if (!entry_path(path, sizeof path, false)) return -ENOENT;
    return unlink(path) == 0 || errno == ENOENT || errno == ENOTDIR ? 0 : -errno;
}

// Whether this session would never run the entry: Hyprland runs none until a session manager such as uwsm starts
// systemd's `xdg-desktop-autostart.target`.
int32_t thalvi_login_unavailable(void) {
    if (!getenv("HYPRLAND_INSTANCE_SIGNATURE")) return 0;
    char state[32] = "";
    FILE *answer = popen("systemctl --user show --property=ActiveState --value xdg-desktop-autostart.target 2>/dev/null", "r");
    if (!answer) return 1;
    if (!fgets(state, sizeof state, answer)) state[0] = 0;
    pclose(answer);
    // An entry that starts Thalvi runs while the target is still coming up.
    return strcmp(state, "active\n") != 0 && strcmp(state, "activating\n") != 0;
}
