// Chooses the desktop that runs, and what is the same on all of them.
#include "desktop.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *hyprland_lacks(int32_t) {
    return "";
}

#define HYPRLAND_CALL(result, name, parameters, arguments) .name = hyprland_##name,
#define GNOME_CALL(result, name, parameters, arguments) .name = gnome_##name,
static const desktop_t HYPRLAND = {DESKTOP_CALLS(HYPRLAND_CALL).lacks = hyprland_lacks, .clipboard_serve = hyprland_clipboard_serve};
static const desktop_t GNOME = {DESKTOP_CALLS(GNOME_CALL).lacks = gnome_lacks, .clipboard_serve = gnome_clipboard_serve};

static const char *variable(const char *name) {
    const char *value = getenv(name);
    return value ? value : "";
}

static bool is_hyprland(void) {
    return *variable("HYPRLAND_INSTANCE_SIGNATURE");
}

static bool is_gnome(void) {
    return !is_hyprland() && strstr(variable("XDG_CURRENT_DESKTOP"), "GNOME") && strcmp(variable("XDG_SESSION_TYPE"), "wayland") == 0;
}

const desktop_t *desktop(void) {
    // Hyprland's calls fail one by one without Hyprland.
    return is_gnome() ? &GNOME : &HYPRLAND;
}

#define PASS_ON(result, name, parameters, arguments) result thalvi_##name parameters { return desktop()->name arguments; }
DESKTOP_CALLS(PASS_ON)

void helper_begin(const char *name) {
    execv("/proc/self/exe", (char *const[]){(char *)name, nullptr});
}

// Runs before the program itself, which a helper never reaches.
[[gnu::constructor]] static void run_helper(int count, char **arguments) {
    if (count != 1) return;
    bool clipboard = strcmp(arguments[0], CLIPBOARD_NAME) == 0;
    if (!clipboard && strcmp(arguments[0], KEY_GUARD_NAME) != 0) return;
    prctl(PR_SET_NAME, arguments[0]);
    if (clipboard) desktop()->clipboard_serve();
    else hyprland_key_guard();
}

// Writes why this desktop lacks something and returns the length, or 0 when it does not.
uint64_t thalvi_app_lacks(int32_t what, char *out, size_t room) {
    char unknown[256];
    const char *why = desktop()->lacks(what);
    if (what == LACKS_SUPPORT && !is_hyprland() && !is_gnome()) {
        const char *name = variable("XDG_CURRENT_DESKTOP"), *kind = variable("XDG_SESSION_TYPE");
        bool other_gnome = strstr(name, "GNOME") && *kind;
        snprintf(unknown, sizeof unknown, "Thalvi supports Hyprland, GNOME on Wayland and Windows; this desktop is %.80s%s%.40s%s.",
            *name ? name : "unknown", other_gnome ? " (" : "", other_gnome ? kind : "", other_gnome ? ")" : "");
        why = unknown;
    }
    size_t length = strlen(why);
    if (length > room) length = room;
    memcpy(out, why, length);
    return length;
}

// Starts the program that `arguments` begin with; nonzero when it cannot be started. An `unseen` one gets no terminal.
static int32_t start(const char *const *arguments, bool unseen) {
    int failure[2], reason = 0;
    if (pipe2(failure, O_CLOEXEC) != 0) return 1;
    pid_t child = fork();
    if (child == 0) {
        // A second process, so that the program is nobody's child and is never waited for.
        if (fork() != 0) _exit(0);
        setsid();
        close_range(STDERR_FILENO + 1, ~0U, CLOSE_RANGE_CLOEXEC);
        int nothing = unseen ? open("/dev/null", O_RDWR | O_CLOEXEC) : -1;
        for (int fd = 0; nothing >= 0 && fd <= STDERR_FILENO; fd++) dup2(nothing, fd);
        execvp(arguments[0], (char *const *)arguments);
        reason = errno;
        write(failure[1], &reason, sizeof reason);
        _exit(127);
    }
    close(failure[1]);
    while (child > 0 && waitpid(child, nullptr, 0) < 0 && errno == EINTR) {}
    // A started program closes the pipe without a word.
    while (read(failure[0], &reason, sizeof reason) < 0 && errno == EINTR) {}
    close(failure[0]);
    return child > 0 && reason == 0 ? 0 : 1;
}

// Starts the settings window, which is next to this program, or in `settings` where both are built.
// It opens at `page` unless that is empty.
int32_t thalvi_app_settings(const char *page, size_t size) {
    static const char *const PLACES[] = {"thalvi-settings", "settings/thalvi-settings"};
    char path[PATH_MAX + 32], name_of_page[64];
    ssize_t length = readlink("/proc/self/exe", path, PATH_MAX);
    if (length <= 0 || size >= sizeof name_of_page) return 1;
    path[length] = 0;
    memcpy(name_of_page, page, size);
    name_of_page[size] = 0;
    char *name = strrchr(path, '/') + 1;
    for (size_t i = 0; i < sizeof PLACES / sizeof *PLACES; i++) {
        strcpy(name, PLACES[i]);
        if (access(path, X_OK) == 0) return start((const char *[]){path, size > 0 ? "--page" : nullptr, name_of_page, nullptr}, false);
    }
    return 1;
}

// Opens a web address in the default browser; nonzero when nothing can open it.
int32_t thalvi_url_open(const char *url, size_t length) {
    char address[4096];
    if (length >= sizeof address) return 1;
    memcpy(address, url, length);
    address[length] = 0;
    return start((const char *[]){"xdg-open", address, nullptr}, false);
}

// Runs this program's `transcript` with `arguments`, a line each, on its own; nonzero when it cannot be started.
int32_t thalvi_app_transcript(const char *arguments, size_t length) {
    char path[PATH_MAX], text[1024];
    const char *all[8] = {path, "transcript"};
    ssize_t size = readlink("/proc/self/exe", path, sizeof path - 1);
    if (size <= 0 || length >= sizeof text) return 1;
    path[size] = 0;
    memcpy(text, arguments, length);
    text[length] = 0;
    size_t count = 2;
    for (char *rest = text, *line; count < 7 && (line = strsep(&rest, "\n"));) all[count++] = line;
    return start(all, true);
}
