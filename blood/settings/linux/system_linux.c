// What the settings window asks of Linux. Every call comes from the window's own thread.
#include <alsa/asoundlib.h>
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
