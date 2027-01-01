// Requests from other programs come through a socket in the session's runtime folder, which is this account's alone. Its name
// is not Thalvi's, so that a command for one of the two never reaches the other.
#include "../port/port.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

enum { WAITING = 16, PAUSE_MS = 100 };

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t woken;
static pthread_once_t once = PTHREAD_ONCE_INIT;

static void prepare(void) {
    pthread_condattr_t steady;
    pthread_condattr_init(&steady);
    pthread_condattr_setclock(&steady, CLOCK_MONOTONIC);
    pthread_cond_init(&woken, &steady);
    pthread_condattr_destroy(&steady);
}

uint64_t port_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}

void port_lock(void) {
    pthread_once(&once, prepare);
    pthread_mutex_lock(&lock);
}

void port_unlock(void) { pthread_mutex_unlock(&lock); }
void port_wake(void) { pthread_cond_broadcast(&woken); }

void port_wait(int ms) {
    if (ms < 0) { pthread_cond_wait(&woken, &lock); return; }
    uint64_t end = port_now() + (uint64_t)ms;
    pthread_cond_timedwait(&woken, &lock, &(struct timespec){.tv_sec = (time_t)(end / 1000), .tv_nsec = (long)(end % 1000) * 1000000});
}

typedef struct { void (*work)(void *); void *with; } start_t;

static void *started(void *given) {
    start_t start = *(start_t *)given;
    free(given);
    start.work(start.with);
    return nullptr;
}

bool port_start(void (*work)(void *), void *with) {
    sigset_t all, before;
    pthread_t thread;
    start_t *start = malloc(sizeof *start);
    if (!start) return false;
    *start = (start_t){work, with};
    // The app takes the signals that end it (`tray_linux.c`).
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int err = pthread_create(&thread, nullptr, started, start);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (err != 0) { free(start); return false; }
    pthread_detach(thread);
    return true;
}

int64_t port_file(const char *path, size_t, uint64_t most, char **bytes) {
    struct stat info;
    // Without the flag, opening a pipe that nobody writes to would wait for a writer.
    int file = open(path, O_RDONLY | O_CLOEXEC | O_NONBLOCK | O_NOCTTY);
    if (file < 0) return errno == ENOENT || errno == ENOTDIR ? -1 : -2;
    int64_t size = -2;
    if (fstat(file, &info) == 0) size = !S_ISREG(info.st_mode) ? -3 : (uint64_t)info.st_size > most ? -5 : info.st_size;
    if (size >= 0 && !(*bytes = malloc((size_t)size + 1))) size = -2;
    int64_t got = 0;
    while (size > got) {
        ssize_t more = read(file, *bytes + got, (size_t)(size - got));
        if (more < 0 && errno == EINTR) continue;
        if (more < 0) size = -2;
        if (more <= 0) break;
        got += more;
    }
    close(file);
    return size < 0 ? size : got;
}

// A connection is its descriptor plus one, so that none is a null pointer.
static int fd_of(void *line) { return (int)(intptr_t)line - 1; }
static void *line_of(int fd) { return (void *)(intptr_t)(fd + 1); }

void port_hang_up(void *line) { close(fd_of(line)); }

static bool ready(int fd, short events, int ms) { return poll(&(struct pollfd){.fd = fd, .events = events}, 1, ms) == 1; }

int64_t port_read(void *line, char *out, size_t room, int ms) {
    if (!ready(fd_of(line), POLLIN, ms)) return -1;
    return recv(fd_of(line), out, room, MSG_DONTWAIT);
}

bool port_write(void *line, const char *text, size_t length, int ms) {
    uint64_t end = port_now() + (uint64_t)ms, now;
    while (length > 0) {
        if ((now = port_now()) >= end || !ready(fd_of(line), POLLOUT, (int)(end - now))) return false;
        ssize_t wrote = send(fd_of(line), text, length, MSG_DONTWAIT | MSG_NOSIGNAL);
        if (wrote < 0 && errno == EAGAIN) continue;
        if (wrote <= 0) return false;
        text += wrote;
        length -= (size_t)wrote;
    }
    return true;
}

// The socket of the app that runs with the data folder `folder`. False without a runtime folder that is closed to others.
static bool place_of(const char *folder, size_t length, struct sockaddr_un *place) {
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    struct stat info;
    if (!runtime || *runtime != '/' || stat(runtime, &info) != 0 || info.st_uid != geteuid() || (info.st_mode & 077) != 0) return false;
    uint64_t hash = 0xcbf29ce484222325;
    for (size_t i = 0; i < length; i++) hash = (hash ^ (uint8_t)folder[i]) * 0x100000001b3;
    *place = (struct sockaddr_un){.sun_family = AF_UNIX};
    return snprintf(place->sun_path, sizeof place->sun_path, "%s/thalvi-blood-%016llx.sock", runtime, (unsigned long long)hash) < (int)sizeof place->sun_path;
}

// Whether the program at the other end runs as this account.
static bool is_mine(int fd) {
    struct ucred who;
    socklen_t size = sizeof who;
    return getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &who, &size) == 0 && who.uid == geteuid();
}

// --- The app's side.

static struct sockaddr_un own_place;
static int listener = -1, stop = -1;
static pthread_t acceptor;

static void *talk(void *line) {
    port_talk(line);
    return nullptr;
}

static void *take_all(void *) {
    while (true) {
        struct pollfd both[] = {{.fd = stop, .events = POLLIN}, {.fd = listener, .events = POLLIN}};
        if (poll(both, 2, -1) < 0 && errno != EINTR) return nullptr;
        if (both[0].revents) return nullptr;
        if (!both[1].revents) continue;
        int fd = accept4(listener, nullptr, nullptr, SOCK_CLOEXEC);
        if (fd < 0) {
            // Such as too many open files; one waiting for the stop is enough of a pause.
            ready(stop, POLLIN, PAUSE_MS);
            continue;
        }
        pthread_t thread;
        bool started = is_mine(fd) && port_enter();
        if (started && pthread_create(&thread, nullptr, talk, line_of(fd)) != 0) {
            port_leave();
            started = false;
        }
        if (started) pthread_detach(thread);
        else close(fd);
    }
}

// Takes requests for the app that runs with the data folder `folder`. Nonzero when that is not possible.
int32_t thalvi_port_open(const char *folder, size_t length) {
    sigset_t all, before;
    if (!place_of(folder, length, &own_place)) return 1;
    int other = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    bool taken = other >= 0 && connect(other, (struct sockaddr *)&own_place, sizeof own_place) == 0;
    if (other >= 0) close(other);
    if (taken) return 1;
    // Nobody answers, so a file there is from a program that could not remove it.
    unlink(own_place.sun_path);
    listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    stop = eventfd(0, EFD_CLOEXEC);
    if (listener < 0 || stop < 0 || bind(listener, (struct sockaddr *)&own_place, sizeof own_place) != 0) goto failed;
    if (chmod(own_place.sun_path, 0600) != 0 || listen(listener, WAITING) != 0) goto made;
    port_began();
    // The app takes the signals that end it (`tray_linux.c`).
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int err = pthread_create(&acceptor, nullptr, take_all, nullptr);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (err == 0) return 0;
made:
    unlink(own_place.sun_path);
failed:
    if (listener >= 0) close(listener);
    if (stop >= 0) close(stop);
    listener = stop = -1;
    return 1;
}

void thalvi_port_close(void) {
    if (listener < 0) return;
    eventfd_write(stop, 1);
    pthread_join(acceptor, nullptr);
    unlink(own_place.sun_path);
    close(listener);
    close(stop);
    listener = stop = -1;
    port_finish();
}

// --- The other side.

void *port_call(const char *folder, size_t length, int ms, int64_t *why) {
    struct sockaddr_un place;
    struct timeval limit = {.tv_sec = ms / 1000, .tv_usec = ms % 1000 * 1000};
    if (!place_of(folder, length, &place)) return nullptr;
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return nullptr;
    // Connecting waits while too many others do.
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, sizeof limit);
    if (connect(fd, (struct sockaddr *)&place, sizeof place) != 0) {
        if (errno == ENOENT || errno == ECONNREFUSED) *why = -1;
    } else if (!is_mine(fd)) {
        *why = -3;
    } else {
        return line_of(fd);
    }
    close(fd);
    return nullptr;
}
