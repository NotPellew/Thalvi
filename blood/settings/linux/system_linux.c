// What the settings window asks of Linux. Every call comes from the window's own thread.
#include <alsa/asoundlib.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

int32_t thalvi_settings_dark(void) {
    static time_t asked;
    static int32_t dark;
    // Asking starts a program, so not on every call.
    time_t now = time(nullptr);
    if (asked && now - asked < 30) return dark;
    asked = now;
    FILE *answer = popen("gsettings get org.gnome.desktop.interface color-scheme 2>/dev/null", "r");
    if (!answer) return dark;
    char line[64] = "";
    if (fgets(line, sizeof line, answer)) dark = strstr(line, "dark") != nullptr;
    pclose(answer);
    return dark;
}

int64_t thalvi_settings_microphones(uint8_t *out, uint64_t room) {
    void **hints;
    uint64_t used = 0;
    int error = snd_device_name_hint(-1, "pcm", &hints);
    if (error < 0) return error;
    for (void **hint = hints; *hint; hint++) {
        char *way = snd_device_name_get_hint(*hint, "IOID");
        char *name = snd_device_name_get_hint(*hint, "DESC");
        // As Thalvi names one without a description.
        if (!name) name = snd_device_name_get_hint(*hint, "NAME");
        if (name && (!way || strcmp(way, "Input") == 0)) {
            size_t n = strcspn(name, "\n");
            if (used + n + 1 <= room) {
                memcpy(out + used, name, n);
                used += n;
                out[used++] = '\n';
            }
        }
        free(way);
        free(name);
    }
    snd_device_name_free_hint(hints);
    return (int64_t)used;
}

int32_t thalvi_settings_open_folder(const uint8_t *path, uint64_t len) {
    char folder[4096];
    if (len >= sizeof folder) return -1;
    memcpy(folder, path, len);
    folder[len] = 0;
    // The kernel reaps the opener.
    signal(SIGCHLD, SIG_IGN);
    pid_t child;
    return posix_spawnp(&child, "xdg-open", nullptr, nullptr, (char *[]){"xdg-open", folder, nullptr}, environ) == 0 ? 0 : -1;
}

int32_t thalvi_settings_keys_start(void) { return 0; }
uint32_t thalvi_settings_keys_next(void) { return 0; }
void thalvi_settings_keys_stop(void) {}

// The dialog is a program of the desktop's: zenity with GNOME's, or else kdialog.
static FILE *dialog;
static char picked[4096];
static size_t picked_length;

static bool on_path(const char *program) {
    const char *folder = getenv("PATH");
    while (folder && *folder) {
        char path[4096];
        size_t length = strcspn(folder, ":");
        int size = snprintf(path, sizeof path, "%.*s/%s", (int)length, folder, program);
        if (length && size > 0 && (size_t)size < sizeof path && access(path, X_OK) == 0) return true;
        folder += length;
        if (*folder) folder++;
    }
    return false;
}

int32_t thalvi_settings_pick_start(const uint8_t *title, uint64_t title_len, const uint8_t *ending, uint64_t ending_len) {
    if (dialog || title_len > 200 || ending_len > 30) return 1;
    if (!on_path("zenity") && !on_path("kdialog")) return 1;
    char name[256], pattern[64];
    snprintf(name, sizeof name, "%.*s", (int)title_len, (const char *)title);
    snprintf(pattern, sizeof pattern, "*%.*s", (int)ending_len, (const char *)ending);
    // As variables, so that the shell takes nothing in them for a command.
    setenv("THALVI_PICK_TITLE", name, 1);
    setenv("THALVI_PICK_PATTERN", pattern, 1);
    dialog = popen("if command -v zenity >/dev/null; then exec zenity --file-selection --title=\"$THALVI_PICK_TITLE\" --file-filter=\"$THALVI_PICK_PATTERN\"; "
                   "else exec kdialog --title \"$THALVI_PICK_TITLE\" --getopenfilename \"$HOME\" \"$THALVI_PICK_PATTERN\"; fi 2>/dev/null", "re");
    if (!dialog) return 1;
    picked_length = 0;
    fcntl(fileno(dialog), F_SETFL, O_NONBLOCK);
    return 0;
}

int32_t thalvi_settings_pick_folder_start(const uint8_t *title, uint64_t title_len) {
    if (dialog || title_len > 200) return 1;
    if (!on_path("zenity") && !on_path("kdialog")) return 1;
    char name[256];
    snprintf(name, sizeof name, "%.*s", (int)title_len, (const char *)title);
    setenv("THALVI_PICK_TITLE", name, 1);
    dialog = popen("if command -v zenity >/dev/null; then exec zenity --file-selection --directory --title=\"$THALVI_PICK_TITLE\"; "
                   "else exec kdialog --title \"$THALVI_PICK_TITLE\" --getexistingdirectory \"$HOME\"; fi 2>/dev/null", "re");
    if (!dialog) return 1;
    picked_length = 0;
    fcntl(fileno(dialog), F_SETFL, O_NONBLOCK);
    return 0;
}

int64_t thalvi_settings_picked(uint8_t *out, uint64_t room) {
    if (!dialog) return 0;
    ssize_t got = read(fileno(dialog), picked + picked_length, sizeof picked - picked_length);
    if (got < 0 && (errno == EAGAIN || errno == EINTR)) return -1;
    if (got > 0) {
        picked_length += (size_t)got;
        if (picked_length < sizeof picked) return -1;
    }
    pclose(dialog);
    dialog = nullptr;
    size_t length = 0;
    while (length < picked_length && picked[length] != '\n') length++;
    // A path that was cut off is none.
    if (got > 0 || length > room) return 0;
    memcpy(out, picked, length);
    return (int64_t)length;
}
