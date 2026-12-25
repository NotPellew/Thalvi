// Recording a call is not there for Windows yet, so this only says so. `thalvi transcript` refuses before it gets here.
#include <stddef.h>
#include <stdint.h>

int32_t thalvi_tape_start(void) { return 1; }

void thalvi_tape_tend(void) {}

void thalvi_tape_reopen(uint32_t which) { (void)which; }

void thalvi_tape_stop(void) {}

uint64_t thalvi_tape_now(void) { return 0; }

int32_t thalvi_tape_state(uint32_t which, char *out, size_t room, uint64_t *length) {
    (void)which, (void)out, (void)room;
    *length = 0;
    return -1;
}

uint64_t thalvi_tape_read(uint32_t which, uint64_t *at, int16_t *out, size_t room) {
    (void)which, (void)at, (void)out, (void)room;
    return 0;
}

void thalvi_tape_attend(void) {}

int32_t thalvi_tape_ended(void) { return 2; }

void thalvi_tape_farewell(const char *text, size_t length) { (void)text, (void)length; }

void thalvi_tape_notify(const char *title, size_t title_length, const char *text, size_t length) {
    (void)title, (void)title_length, (void)text, (void)length;
}

int64_t thalvi_tape_ask(char *out, size_t room) {
    (void)out, (void)room;
    return -1;
}
