// The Whisper helper, on a port that this program opens and keeps for as long as anything can be sent to it. So no other program gets
// the port, also not while the model loads or once the helper has ended. As in Thalvi's `host/linux/helper.rs`.
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

typedef struct {
    int port, life, errors;
    pid_t process;
    bool ended;
    int64_t code;
} Helper;

// Kills the helper once the other end of its third file closes, which the system does when this program is gone. A signal at the
// parent's death would not do: it comes when the thread ends that started the helper.
#define TIED "(read -r _ <&3; kill -KILL 0) </dev/null 2>/dev/null & exec \"$0\" \"$@\" 3<&-"

// The same file under a number that none of the helper's first four has.
static int above(int fd) {
    int moved = fd < 0 ? -1 : fcntl(fd, F_DUPFD_CLOEXEC, 10);
    if (fd >= 0) close(fd);
    return moved;
}

static int hold(uint32_t *port) {
    int held = above(socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0));
    struct sockaddr_in at = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t size = sizeof at;
    if (held >= 0 && (bind(held, (struct sockaddr *)&at, sizeof at) || listen(held, SOMAXCONN) || getsockname(held, (struct sockaddr *)&at, &size))) {
        int failed = errno;
        close(held);
        errno = failed;
        return -1;
    }
    *port = ntohs(at.sin_port);
    return held;
}

void thalvi_serve_stop(uint64_t handle) {
    Helper *h = (Helper *)handle;
    if (h->process > 0) {
        // The group lives for as long as what waits for this program's end.
        kill(-h->process, SIGKILL);
        if (!h->ended) while (waitpid(h->process, nullptr, 0) < 0 && errno == EINTR) {}
    }
    if (h->life >= 0) close(h->life);
    if (h->errors >= 0) close(h->errors);
    if (h->port >= 0) close(h->port);
    free(h);
}

// Starts `program` with `args`, each of which ends with a zero, and unless `card` is negative with only that one of Vulkan's cards to see.
// Returns 0, or the system's number for what went wrong.
int32_t thalvi_serve_start(const char *program, size_t program_length, const char *args, size_t length, int32_t card, uint64_t *handle, uint32_t *port) {
    size_t count = 0;
    for (size_t i = 0; i < length; ++i) count += !args[i];
    size_t known = 0;
    while (environ[known]) ++known;
    Helper *h = calloc(1, sizeof *h);
    char chosen[48], **around = calloc(known + 2, sizeof *around);
    char *path = strndup(program, program_length), **line = calloc(count + 5, sizeof *line);
    int life[2] = {-1, -1}, errors[2] = {-1, -1}, failed = 0;
    if (!h || !path || !line || !around) { free(h); free(path); free(line); free(around); return ENOMEM; }
    memcpy(around, environ, known * sizeof *around);
    // Which of Vulkan's cards ggml sees, by their places in its list. Who set this by hand has chosen.
    snprintf(chosen, sizeof chosen, "GGML_VK_VISIBLE_DEVICES=%d", (int)card);
    if (card >= 0 && !getenv("GGML_VK_VISIBLE_DEVICES")) around[known] = chosen;
    *h = (Helper){.life = -1, .errors = -1};
    // The shell would say so only in words.
    if (access(path, X_OK)) failed = errno;
    if ((h->port = hold(port)) < 0 || pipe2(life, O_CLOEXEC) || pipe2(errors, O_CLOEXEC | O_NONBLOCK)) failed = failed ? failed : errno;
    life[0] = above(life[0]);
    errors[1] = above(errors[1]);
    h->life = life[1];
    h->errors = errors[0];
    if (!failed && (life[0] < 0 || errors[1] < 0)) failed = EMFILE;
    // It writes its errors as any program does: waiting while nobody takes them.
    if (!failed && fcntl(errors[1], F_SETFL, 0)) failed = errno;
    if (!failed) {
        size_t n = 0;
        line[n++] = (char[]){"sh"};
        line[n++] = (char[]){"-c"};
        line[n++] = (char[]){TIED};
        line[n++] = path;
        for (size_t from = 0; from < length; from += strlen(args + from) + 1) line[n++] = (char *)args + from;
        posix_spawn_file_actions_t files;
        posix_spawnattr_t how;
        sigset_t none, usual;
        sigemptyset(&none);
        sigemptyset(&usual);
        sigaddset(&usual, SIGPIPE);
        posix_spawn_file_actions_init(&files);
        posix_spawn_file_actions_adddup2(&files, h->port, 0);
        posix_spawn_file_actions_addopen(&files, 1, "/dev/null", O_WRONLY, 0);
        posix_spawn_file_actions_adddup2(&files, errors[1], 2);
        posix_spawn_file_actions_adddup2(&files, life[0], 3);
        posix_spawnattr_init(&how);
        posix_spawnattr_setflags(&how, POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF);
        posix_spawnattr_setpgroup(&how, 0);
        posix_spawnattr_setsigmask(&how, &none);
        posix_spawnattr_setsigdefault(&how, &usual);
        failed = posix_spawn(&h->process, "/bin/sh", &files, &how, line, around);
        if (failed) h->process = 0;
        posix_spawnattr_destroy(&how);
        posix_spawn_file_actions_destroy(&files);
    }
    if (life[0] >= 0) close(life[0]);
    if (errors[1] >= 0) close(errors[1]);
    free(path);
    free(line);
    free(around);
    if (!failed) { *handle = (uint64_t)h; return 0; }
    thalvi_serve_stop((uint64_t)h);
    return failed;
}

// What it has written and nobody has read yet; 0 when that is nothing.
uint64_t thalvi_serve_said(uint64_t handle, char *out, size_t room) {
    ssize_t got = read(((Helper *)handle)->errors, out, room);
    return got > 0 ? (uint64_t)got : 0;
}

// Whether it has ended, and its exit code, which is negative when a signal ended it.
int32_t thalvi_serve_ended(uint64_t handle, int64_t *code) {
    Helper *h = (Helper *)handle;
    int status = 0;
    if (!h->ended) {
        pid_t got = waitpid(h->process, &status, WNOHANG);
        if (got == 0 || (got < 0 && errno == EINTR)) return 0;
        h->ended = true;
        h->code = got > 0 && WIFEXITED(status) ? WEXITSTATUS(status) : -1;
    }
    *code = h->code;
    return 1;
}
