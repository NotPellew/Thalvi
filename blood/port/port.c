// Requests from other programs, one line each way. Threads of the connections leave them here, and the app takes and answers
// them one after the other or at the same time.
#include "port.h"
#include <stdlib.h>
#include <string.h>

enum {
    // How many are answered at once, and how many connections may be told that this is too much.
    SLOTS = 8,
    THREADS = 64,
    // As in Thalvi: room for 1,000 replacements of the greatest length.
    MOST_ASKED = 2 * 1024 * 1024,
    MOST_ANSWERED = 1024 * 1024,
    // How much of a longer request is read and dropped, so that its sender can read the refusal.
    MOST_DROPPED = 16 * 1024 * 1024,
    READ_MS = 2000,
    WRITE_MS = 5000,
    // How long the last replies may take to be written when the app ends.
    LAST_MS = 1000,
    BLOCK = 64 * 1024,
};

#define BUSY "{\"ok\":false,\"error\":\"Thalvi is busy. Try again in a moment.\"}"
#define TOO_LONG "{\"ok\":false,\"error\":\"That request is too long.\"}"

typedef struct {
    enum { FREE, READING, ASKED, TAKEN, ANSWERED } state;
    uint64_t id;
    // The request and then the reply.
    char *text;
    size_t length;
} slot_t;

static slot_t slots[SLOTS];
static uint64_t last_id;
static int talking;
static bool taking;

typedef enum { LINE, NOTHING, LONG } got_t;

// Reads up to the first line break or the end, `most` bytes at most. The caller frees `*text`.
static got_t read_line(void *line, size_t most, int ms, char **text, size_t *length) {
    size_t room = 0, size = 0;
    char *all = nullptr;
    uint64_t end = port_now() + (uint64_t)ms;
    *text = nullptr;
    while (true) {
        if (size == room) {
            room = room ? room * 2 : 4096;
            if (room > most + BLOCK) room = most + BLOCK;
            char *more = realloc(all, room);
            if (!more) break;
            all = more;
        }
        uint64_t now = port_now();
        int64_t got = now < end ? port_read(line, all + size, room - size, (int)(end - now)) : -1;
        if (got < 0) break;
        char *stop = got > 0 ? memchr(all + size, '\n', (size_t)got) : nullptr;
        size = stop ? (size_t)(stop - all) : size + (size_t)got;
        if (size > most) {
            free(all);
            return LONG;
        }
        if (stop || (got == 0 && size > 0)) {
            *text = all;
            *length = size;
            return LINE;
        }
        if (got == 0) break;
    }
    free(all);
    return NOTHING;
}

static void reply(void *line, const char *text, size_t length) {
    char *all = malloc(length + 1);
    if (!all) return;
    memcpy(all, text, length);
    all[length] = '\n';
    port_write(line, all, length + 1, WRITE_MS);
    free(all);
}

// Leaves the request in `text` for the app and waits for the reply, which takes its place. False when the app ends first.
static bool asked(slot_t *slot, char *text, size_t length) {
    port_lock();
    slot->text = text;
    slot->length = length;
    slot->id = ++last_id;
    slot->state = ASKED;
    port_wake();
    while (taking && slot->state != ANSWERED) port_wait(-1);
    bool answered = slot->state == ANSWERED;
    port_unlock();
    return answered;
}

void port_talk(void *line) {
    slot_t *slot = nullptr;
    char *text;
    size_t length = 0;
    port_lock();
    for (int i = 0; i < SLOTS && !slot; i++) if (slots[i].state == FREE) slot = &slots[i];
    if (slot) slot->state = READING;
    port_unlock();
    got_t got = read_line(line, MOST_ASKED, READ_MS, &text, &length);
    if (got != NOTHING && !slot) {
        reply(line, BUSY, strlen(BUSY));
        free(text);
    } else if (got == LONG) {
        reply(line, TOO_LONG, strlen(TOO_LONG));
    } else if (got == LINE) {
        if (asked(slot, text, length)) reply(line, slot->text, slot->length);
        // The app may still hold the number of a request that it did not answer in time.
        port_lock();
        slot->state = READING;
        text = slot->text;
        slot->text = nullptr;
        port_unlock();
        free(text);
    }
    if (got == LONG) {
        uint64_t end = port_now() + READ_MS, now;
        size_t all = 0;
        int64_t more = 1;
        char *block = malloc(BLOCK);
        while (block && more > 0 && all < MOST_DROPPED && (now = port_now()) < end) {
            more = port_read(line, block, BLOCK, (int)(end - now));
            if (more > 0) all += (size_t)more;
        }
        free(block);
    }
    port_hang_up(line);
    port_lock();
    if (slot) slot->state = FREE;
    talking--;
    port_wake();
    port_unlock();
}

bool port_enter(void) {
    port_lock();
    bool may = taking && talking < THREADS;
    if (may) talking++;
    port_unlock();
    return may;
}

void port_leave(void) {
    port_lock();
    talking--;
    port_wake();
    port_unlock();
}

void port_began(void) {
    port_lock();
    taking = true;
    port_unlock();
}

void port_finish(void) {
    uint64_t end = port_now() + LAST_MS, now;
    port_lock();
    taking = false;
    port_wake();
    while (talking > 0 && (now = port_now()) < end) port_wait((int)(end - now));
    port_unlock();
}

// --- What the app calls.

// The oldest request nobody took yet, waiting at most `ms` for one: its number, or 0. `length` gets its bytes.
uint64_t thalvi_port_next(int32_t ms, uint64_t *length) {
    uint64_t end = port_now() + (uint64_t)ms, now, id = 0;
    port_lock();
    while (true) {
        slot_t *next = nullptr;
        for (int i = 0; i < SLOTS; i++) if (slots[i].state == ASKED && (!next || slots[i].id < next->id)) next = &slots[i];
        if (next) {
            next->state = TAKEN;
            *length = next->length;
            id = next->id;
            break;
        }
        if (!taking || (now = port_now()) >= end) break;
        port_wait((int)(end - now));
    }
    port_unlock();
    return id;
}

static slot_t *taken(uint64_t id) {
    for (int i = 0; i < SLOTS; i++) if (slots[i].state == TAKEN && slots[i].id == id) return &slots[i];
    return nullptr;
}

// Copies that request.
void thalvi_port_take(uint64_t id, char *out, size_t room) {
    port_lock();
    const slot_t *slot = taken(id);
    if (slot) memcpy(out, slot->text, slot->length < room ? slot->length : room);
    port_unlock();
}

// Answers it, unless its sender is gone.
void thalvi_port_answer(uint64_t id, const char *text, size_t length) {
    char *copy = malloc(length + 1);
    if (!copy) return;
    memcpy(copy, text, length);
    port_lock();
    slot_t *slot = taken(id);
    if (slot) {
        free(slot->text);
        slot->text = copy;
        slot->length = length;
        slot->state = ANSWERED;
        port_wake();
    } else {
        free(copy);
    }
    port_unlock();
}

// Asks the app that runs with the data folder `folder` and returns the length of its reply. -1 when none runs, -2 when it
// could not be asked, -3 when somebody else's program answers there, -4 when it took longer than `ms`, -5 when it hung up, and
// -6 when the reply was too long.
int64_t thalvi_port_ask(const char *folder, size_t folder_length, const char *request, size_t length, int32_t ms, char *out, size_t room) {
    int64_t why = -2;
    uint64_t end = port_now() + (uint64_t)ms, now;
    void *line = port_call(folder, folder_length, ms, &why);
    if (!line) return why;
    char *all = malloc(length + 1), *text = nullptr;
    size_t size = 0;
    why = -2;
    if (all) {
        memcpy(all, request, length);
        all[length] = '\n';
        now = port_now();
        why = -4;
        if (now < end && port_write(line, all, length + 1, (int)(end - now))) {
            now = port_now();
            got_t got = now < end ? read_line(line, MOST_ANSWERED, (int)(end - now), &text, &size) : NOTHING;
            if (got == LONG || (got == LINE && size > room)) why = -6;
            else if (got == LINE && size > 0) { memcpy(out, text, size); why = (int64_t)size; }
            else if (port_now() < end) why = -5;
        }
    }
    free(text);
    free(all);
    port_hang_up(line);
    return why;
}

// --- Files that another program names. Opening one can take as long as the server it is on does, so a thread does it that can
// be left behind.

enum { READERS = 4 };

typedef struct {
    enum { GOING, OVER, LEFT } state;
    uint64_t most;
    int64_t result;
    char *bytes;
    size_t length;
    char path[];
} file_t;

static int readers;
static file_t *read_file;

static void drop_file(file_t *file) {
    free(file->bytes);
    free(file);
}

static void read_it(void *given) {
    file_t *file = given;
    file->result = port_file(file->path, file->length, file->most, &file->bytes);
    port_lock();
    readers--;
    bool left = file->state == LEFT;
    if (!left) file->state = OVER;
    port_wake();
    port_unlock();
    if (left) drop_file(file);
}

// Reads a regular file of at most `most` bytes for `thalvi_port_file_take` and returns its length. -1 when there is none, -2
// when it cannot be read, -3 when it is no regular file, -4 when it took longer than `ms` or the app ends, -5 when it is
// larger, and -6 when too many are still being read. One caller at a time.
int64_t thalvi_port_file(const char *path, size_t length, uint64_t most, int32_t ms) {
    uint64_t end = port_now() + (uint64_t)ms, now;
    file_t *file = calloc(1, sizeof *file + length + 1);
    if (!file) return -2;
    memcpy(file->path, path, length);
    file->length = length;
    file->most = most;
    port_lock();
    bool may = taking && readers < READERS;
    if (may) readers++;
    port_unlock();
    if (!may) { free(file); return -6; }
    if (!port_start(read_it, file)) {
        port_lock();
        readers--;
        port_unlock();
        free(file);
        return -6;
    }
    port_lock();
    while (taking && file->state == GOING && (now = port_now()) < end) port_wait((int)(end - now));
    bool over = file->state == OVER;
    if (!over) file->state = LEFT;
    port_unlock();
    if (!over) return -4;
    int64_t result = file->result;
    if (result < 0) { drop_file(file); return result; }
    read_file = file;
    return result;
}

void thalvi_port_file_take(char *out, size_t room) {
    if (!read_file) return;
    memcpy(out, read_file->bytes, (size_t)read_file->result < room ? (size_t)read_file->result : room);
    drop_file(read_file);
    read_file = nullptr;
}
