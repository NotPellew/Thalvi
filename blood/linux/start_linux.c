// Starting without a terminal, and quitting from another process.
#include <dirent.h>
#include <limits.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

enum { QUIT_MS = 10000, FORCE_MS = 8000, ASK_MS = 100 };

static bool heard = true;

// Whether a terminal or another program gets what this one prints. From a menu it goes to the journal or nowhere.
int32_t thalvi_start_output(void) {
    heard = isatty(STDERR_FILENO) || isatty(STDOUT_FILENO);
    return heard;
}

// Tells news while the app goes on, when nobody can read it in a terminal.
void thalvi_start_notice(const char *title, size_t title_length, const char *text, size_t length) {
    char head[128], body[4096];
    pid_t child;
    if (heard) return;
    snprintf(head, sizeof head, "%.*s", (int)title_length, title);
    snprintf(body, sizeof body, "%.*s", (int)length, text);
    // Without `notify-send` the journal still has the text.
    posix_spawnp(&child, "notify-send", nullptr, nullptr, (char *[]){"notify-send", head, body, nullptr}, environ);
}

// Says why the app ends.
void thalvi_start_alert(const char *text, size_t length) {
    static const char name[] = "Thalvi in Blood";
    thalvi_start_notice(name, sizeof name - 1, text, length);
}

// Whether `pid` runs one of the two programs in `folder`. The helpers that keep the clipboard and remove the keys run the
// same file under names of their own, and have to go on.
static bool is_other(pid_t pid, const char *folder) {
    char link[64], path[PATH_MAX], name[32] = "";
    snprintf(link, sizeof link, "/proc/%d/comm", (int)pid);
    FILE *file = fopen(link, "r");
    if (!file) return false;
    if (!fgets(name, sizeof name, file)) name[0] = 0;
    fclose(file);
    name[strcspn(name, "\n")] = 0;
    // The kernel cuts names after 15 bytes, which "thalvi-settings" has.
    // "thalvi-blood" is what older copies were started as.
    if (strcmp(name, "thalvi") != 0 && strcmp(name, "thalvi-settings") != 0 && strcmp(name, "thalvi-blood") != 0) return false;
    snprintf(link, sizeof link, "/proc/%d/exe", (int)pid);
    ssize_t length = readlink(link, path, sizeof path - 1);
    if (length <= 0) return false;
    path[length] = 0;
    char *slash = strrchr(path, '/');
    if (!slash) return false;
    *slash = 0;
    return strcmp(path, folder) == 0;
}

// Asks each other process of this installation to quit, when `now`, and returns how many there are. One that is asked twice
// ends at once.
static int others(const char *folder, bool now) {
    DIR *all = opendir("/proc");
    int count = 0;
    for (const struct dirent *entry; all && (entry = readdir(all));) {
        pid_t pid = (pid_t)strtol(entry->d_name, nullptr, 10);
        if (pid <= 0 || pid == getpid() || !is_other(pid, folder)) continue;
        count++;
        if (now) kill(pid, SIGTERM);
    }
    if (all) closedir(all);
    return count;
}

// Has the other processes of this installation quit, and waits for them. Nonzero when one is still there after ten seconds.
int32_t thalvi_start_quit(void) {
    char folder[PATH_MAX];
    ssize_t length = readlink("/proc/self/exe", folder, sizeof folder - 1);
    if (length <= 0) return 1;
    folder[length] = 0;
    *strrchr(folder, '/') = 0;
    int left = others(folder, true);
    for (int waited = 0; left > 0 && waited < QUIT_MS; waited += ASK_MS) {
        nanosleep(&(struct timespec){.tv_nsec = ASK_MS * 1000000L}, nullptr);
        left = others(folder, waited == FORCE_MS);
    }
    return left > 0;
}

// Writes what the environment says of the user's languages: LANGUAGE, LC_ALL, LC_MESSAGES and LANG, one to a line, and returns the length.
uint64_t thalvi_start_languages(char *out, size_t room) {
    static const char *const names[] = {"LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"};
    size_t length = 0;
    for (size_t i = 0; i < sizeof names / sizeof *names; ++i) {
        const char *value = getenv(names[i]);
        size_t size = value ? strlen(value) : 0;
        if (length + size + 1 > room) return 0;
        if (size) memcpy(out + length, value, size);
        length += size;
        out[length++] = '\n';
    }
    return length;
}
