// TinyASR with the packs of the chosen languages, and its model that tells those apart. include/ holds the headers of
// the commit in Cargo.toml, unchanged but for their line endings. The library is loaded when the model is first needed, so
// that the program starts without it.
//
// Every function may be called from any thread, but only one at a time may use the same model. A function that can fail
// returns 0 when it worked, and else writes why into `why`.
#include <cpuid.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../onnx/library.h"
#include "include/tinyasr.h"
#include "include/tinylid.h"

#define CALLS(X)                                                                                                                                   \
    X(tinyasr_load_file) X(tinyasr_free) X(tinyasr_set_threads) X(tinyasr_session_new) X(tinyasr_session_set_context) X(tinyasr_session_push)        \
    X(tinyasr_session_finish) X(tinyasr_session_free) X(tinylid_load) X(tinylid_free) X(tinylid_set_vad) X(tinylid_speech)          \
    X(tinylid_predict) X(tinylid_num_languages) X(tinylid_language)

static struct {
#define DECLARE(name) typeof(name) *name;
    CALLS(DECLARE)
} lib;
static bool loaded;

// Blood allows fewer: see `languages.blood`.
enum { MOST = 8 };

typedef struct {
    tinyasr_models *packs[MOST];
    size_t pack_count;
    struct {
        tinyasr_models *pack;
        // As the library and the model for languages name it, and where it is among the languages that the latter knows.
        char code[32];
        uint32_t place;
    } spoken[MOST];
    size_t spoken_count;
    // Not there when only one language is chosen.
    TinylidModel *detector;
    tinyasr_session *session;
    // What the session said last. It belongs to the session.
    const char *said;
} Tiny;

static int32_t refuse(const char *reason, char *why, size_t room) {
    snprintf(why, room, "%s", reason);
    return 1;
}

static bool copied(char *out, size_t room, const char *text, size_t length) {
    if (length >= room || memchr(text, 0, length)) return false;
    memcpy(out, text, length);
    out[length] = 0;
    return true;
}

// Whether the processor and the system have AVX. Without it TinyASR falls back to code that is too slow to dictate.
int32_t thalvi_tiny_fits(void) {
    unsigned a, b, c, d, low, high;
    unsigned wanted = 1u << 27 | 1u << 28;
    if (!__get_cpuid(1, &a, &b, &c, &d) || (c & wanted) != wanted) return 0;
    __asm__("xgetbv" : "=a"(low), "=d"(high) : "c"(0));
    return (low & 6) == 6;
}

// Loads the library at `path`; again is free.
int32_t thalvi_tiny_start(const char *path, size_t length, char *why, size_t room) {
    char file[4096];
    if (loaded) return 0;
    if (!copied(file, sizeof file, path, length)) return refuse("its path cannot be used", why, room);
#define FIND(name) \
    if (!(lib.name = (typeof(name) *)thalvi_onnx_symbol(file, #name))) return refuse("the system could not load it", why, room);
    CALLS(FIND)
    loaded = true;
    return 0;
}

void thalvi_tiny_close(uint64_t handle) {
    Tiny *t = (Tiny *)handle;
    lib.tinyasr_session_free(t->session);
    for (size_t i = 0; i < t->pack_count; ++i) lib.tinyasr_free(t->packs[i]);
    lib.tinylid_free(t->detector);
    free(t);
    thalvi_onnx_trim();
}

// Begins without any language. `detector` is the model that tells languages, which needs the voice detector; it may be empty.
int32_t thalvi_tiny_open(const uint8_t *voice, size_t voice_size, const uint8_t *detector, size_t detector_size, uint64_t *handle, char *why, size_t room) {
    Tiny *t = calloc(1, sizeof *t);
    if (!t) return refuse("there is not enough memory", why, room);
    if (detector_size && (!(t->detector = lib.tinylid_load(detector, detector_size)) || lib.tinylid_set_vad(t->detector, voice, voice_size))) {
        thalvi_tiny_close((uint64_t)t);
        return refuse("its model for languages is damaged", why, room);
    }
    *handle = (uint64_t)t;
    return 0;
}

// Reads the pack at `path`, whose languages come next, to run on so many threads. It wants the voice detector at `voice` as well.
int32_t thalvi_tiny_pack(uint64_t handle, const char *path, size_t path_length, const char *voice, size_t voice_length, uint32_t threads, char *why, size_t room) {
    Tiny *t = (Tiny *)handle;
    char pack[4096], detector[4096];
    if (t->pack_count == MOST) return refuse("there are too many languages", why, room);
    if (!copied(pack, sizeof pack, path, path_length) || !copied(detector, sizeof detector, voice, voice_length)) return refuse("its path cannot be used", why, room);
    tinyasr_models *read = lib.tinyasr_load_file(pack, detector, why, room);
    if (!read) return 1;
    lib.tinyasr_set_threads(read, threads);
    t->packs[t->pack_count++] = read;
    return 0;
}

// Adds a language of the last pack, which the library calls `code` and the model for languages `sound`.
int32_t thalvi_tiny_language(uint64_t handle, const char *code, size_t code_length, const char *sound, size_t sound_length, char *why, size_t room) {
    Tiny *t = (Tiny *)handle;
    char name[32];
    if (t->spoken_count == MOST || !t->pack_count) return refuse("there are too many languages", why, room);
    typeof(&t->spoken[0]) next = &t->spoken[t->spoken_count];
    if (!copied(next->code, sizeof next->code, code, code_length) || !copied(name, sizeof name, sound, sound_length)) return refuse("a language has no usable name", why, room);
    next->pack = t->packs[t->pack_count - 1];
    if (t->detector) {
        uint32_t known = lib.tinylid_num_languages(t->detector), i = 0;
        while (i < known && strcmp(lib.tinylid_language(t->detector, i), name)) ++i;
        if (i == known) return refuse("its model for languages lacks one that is chosen", why, room);
        next->place = i;
    }
    ++t->spoken_count;
    return 0;
}

// Begins to hear the language that was added as number `language`, and ends what was heard before. `words` are favoured, one to a line.
int32_t thalvi_tiny_begin(uint64_t handle, uint64_t language, const char *words, size_t length, char *why, size_t room) {
    Tiny *t = (Tiny *)handle;
    char *text = calloc(length + 1, 1);
    if (!text) return refuse("there is not enough memory", why, room);
    if (length) memcpy(text, words, length);
    lib.tinyasr_session_free(t->session);
    t->said = nullptr;
    // Beam 0 is the default, 4. With `low_cpu`, the words that show while somebody speaks come from a greedy search, which does not
    // know the favoured words.
    t->session = lib.tinyasr_session_new(t->spoken[language].pack, t->spoken[language].code, thalvi_seconds, 0, 0, why, room);
    lib.tinyasr_session_set_context(t->session, nullptr, text, nullptr, 0);
    free(text);
    return !t->session;
}

static uint64_t keep(Tiny *t, const char *said) {
    t->said = said;
    return said ? strlen(said) : 0;
}

// Both return the length of the events for thalvi_tiny_said. Nothing can be heard after the end.
uint64_t thalvi_tiny_hear(uint64_t handle, const float *samples, size_t count) {
    Tiny *t = (Tiny *)handle;
    return keep(t, lib.tinyasr_session_push(t->session, samples, count));
}

uint64_t thalvi_tiny_end(uint64_t handle) {
    Tiny *t = (Tiny *)handle;
    return keep(t, lib.tinyasr_session_finish(t->session));
}

// The events of the last call, as JSON. `room` is at most their length.
void thalvi_tiny_said(uint64_t handle, char *out, size_t room) {
    if (room) memcpy(out, ((Tiny *)handle)->said, room);
}

// Copies what is speech in the samples, with 0.2 s around each stretch of it, to `out`, which has room for all, and returns
// how many there are.
uint64_t thalvi_tiny_speech(uint64_t handle, const float *samples, size_t count, float *out, size_t room) {
    int64_t heard = room < count ? 0 : lib.tinylid_speech(((Tiny *)handle)->detector, samples, count, out);
    return heard > 0 ? (uint64_t)heard : 0;
}

// How likely this speech is in each of the languages, in the order they were added, if it is in one of them.
void thalvi_tiny_odds(uint64_t handle, const float *speech, size_t count, float *out, size_t room) {
    Tiny *t = (Tiny *)handle;
    float sum = 0, *all = malloc(lib.tinylid_num_languages(t->detector) * sizeof *all);
    bool told = all && count && !lib.tinylid_predict(t->detector, speech, count, 16000, 0, all);
    for (size_t i = 0; i < t->spoken_count && i < room; ++i) sum += out[i] = told ? all[t->spoken[i].place] + 1e-9f : 1;
    for (size_t i = 0; i < t->spoken_count && i < room; ++i) out[i] /= sum;
    free(all);
}
