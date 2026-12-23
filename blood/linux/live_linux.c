// A piece of memory in which the running program shows the settings window's helper what goes on. Writing to it
// never waits for the reader. It is a file in the session's runtime folder, which is in memory and this account's alone.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include "hyprland.h"

enum { SLOTS = 2, ROOM = 1 << 18 };

typedef struct {
    // Odd while the text is being written.
    _Atomic uint32_t turn;
    uint32_t length;
    char text[ROOM];
} slot_t;

typedef struct {
    // The bits of a float.
    _Atomic uint32_t level;
    _Atomic uint32_t wishes;
    slot_t slots[SLOTS];
} live_t;

static int file = -1;
static live_t *live;
static char place[PATH_MAX];

// One file for each data folder, so that a second program with its own folder has its own memory. Returns it open, or -1
// also when others could read it.
static int open_file(const char *folder, size_t length, int flags, char path[PATH_MAX]) {
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    struct stat info;
    if (!runtime || *runtime != '/') return -1;
    uint64_t hash = 0xcbf29ce484222325;
    for (size_t i = 0; i < length; i++) hash = (hash ^ (uint8_t)folder[i]) * 0x100000001b3;
    if (snprintf(path, PATH_MAX, "%s/thalvi-blood-%016llx", runtime, (unsigned long long)hash) >= PATH_MAX) return -1;
    int fd = open(path, O_RDWR | O_CLOEXEC | O_NOFOLLOW | flags, 0600);
    if (fd < 0) return -1;
    if (fstat(fd, &info) == 0 && S_ISREG(info.st_mode) && info.st_uid == geteuid() && (info.st_mode & 077) == 0) return fd;
    close(fd);
    return -1;
}

static live_t *map(int fd) {
    void *at = mmap(nullptr, sizeof(live_t), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    return at == MAP_FAILED ? nullptr : at;
}

// Makes the memory that belongs to `folder`. Nonzero when that failed; then nothing is shown.
int32_t thalvi_live_open(const char *folder, size_t length) {
    file = open_file(folder, length, O_CREAT, place);
    if (file < 0) return 1;
    // The lock says that the program runs. A reader that looks for it holds it for a moment only.
    for (int i = 0; i < 20 && flock(file, LOCK_EX | LOCK_NB) != 0; i++) nanosleep(&(struct timespec){.tv_nsec = 5000000}, nullptr);
    // Emptied first: what a program that crashed left there is over.
    if (flock(file, LOCK_EX | LOCK_NB) == 0 && ftruncate(file, 0) == 0 && ftruncate(file, sizeof(live_t)) == 0) live = map(file);
    if (live) {
        // The lock lasts as long as any mapping, and the helper that keeps the clipboard outlives this program.
        madvise(live, sizeof(live_t), MADV_DONTFORK);
        return 0;
    }
    close(file);
    file = -1;
    return 1;
}

void thalvi_live_close(void) {
    if (live) {
        munmap(live, sizeof(live_t));
        unlink(place);
    }
    if (file >= 0) close(file);
    live = nullptr;
    file = -1;
}

void thalvi_live_level(float level) {
    uint32_t bits;
    memcpy(&bits, &level, sizeof bits);
    if (live) atomic_store_explicit(&live->level, bits, memory_order_relaxed);
}

// Puts `text` into a slot. Nonzero when it does not fit; then the old one stays.
int32_t thalvi_live_tell(uint32_t slot, const char *text, size_t length) {
    if (!live || slot >= SLOTS || length > ROOM) return 1;
    slot_t *s = &live->slots[slot];
    atomic_fetch_add(&s->turn, 1);
    memcpy(s->text, text, length);
    s->length = (uint32_t)length;
    atomic_fetch_add(&s->turn, 1);
    return 0;
}

// What was wished for since the last call, a bit each.
uint32_t thalvi_live_wishes(void) {
    return live ? atomic_exchange(&live->wishes, 0) : 0;
}

// The memory of the program that runs with `folder`; null when none runs.
static live_t *look(const char *folder, size_t length) {
    char path[PATH_MAX];
    struct stat info;
    int fd = open_file(folder, length, 0, path);
    if (fd < 0) return nullptr;
    bool runs = flock(fd, LOCK_SH | LOCK_NB) != 0 && errno == EWOULDBLOCK;
    live_t *seen = runs && fstat(fd, &info) == 0 && info.st_size == sizeof(live_t) ? map(fd) : nullptr;
    close(fd);
    return seen;
}

// Copies a slot of the program that runs with `folder` and returns the length, or -1 when none runs.
// -2 when the text changed all the time.
int64_t thalvi_live_look(const char *folder, size_t length, uint32_t slot, float *level, char *out, size_t room) {
    live_t *seen = slot < SLOTS ? look(folder, length) : nullptr;
    if (!seen) return -1;
    uint32_t bits = atomic_load(&seen->level);
    memcpy(level, &bits, sizeof bits);
    int64_t got = -2;
    slot_t *s = &seen->slots[slot];
    for (int i = 0; i < 100 && got < 0; i++) {
        uint32_t turn = atomic_load(&s->turn);
        uint32_t size = s->length;
        if (turn % 2 == 0 && size <= ROOM && size <= room) {
            memcpy(out, s->text, size);
            atomic_thread_fence(memory_order_seq_cst);
            if (atomic_load(&s->turn) == turn) got = size;
        }
        if (got < 0) sched_yield();
    }
    munmap(seen, sizeof(live_t));
    return got;
}

// Wishes for `wish` from the program that runs with `folder`, and takes back `not`. Nonzero when none runs.
int32_t thalvi_live_wish(const char *folder, size_t length, uint32_t wish, uint32_t not) {
    live_t *seen = look(folder, length);
    if (!seen) return 1;
    atomic_fetch_and(&seen->wishes, ~not);
    atomic_fetch_or(&seen->wishes, wish);
    munmap(seen, sizeof(live_t));
    return 0;
}

// Whether `window` is an app of the user's and not Thalvi's settings. Hyprland names only real windows as the one in front.
int32_t thalvi_live_app(uint64_t window) {
    const char *answer = window ? hyprland_ask("activewindow") : nullptr;
    return answer && !strstr(answer, "\n\ttitle: Thalvi settings\n");
}
