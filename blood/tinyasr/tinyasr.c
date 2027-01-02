// TinyASR with its two packs for English and German, and its model that tells the two apart. include/ holds the headers of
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

#define CALLS(X)                                                                                                            \
    X(tinyasr_load_file) X(tinyasr_free) X(tinyasr_session_new) X(tinyasr_session_set_context) X(tinyasr_session_push)        \
    X(tinyasr_session_finish) X(tinyasr_session_free) X(tinylid_load) X(tinylid_free) X(tinylid_set_vad) X(tinylid_speech)   \
    X(tinylid_predict) X(tinylid_num_languages) X(tinylid_language)

static struct {
#define DECLARE(name) typeof(name) *name;
    CALLS(DECLARE)
} lib;
static bool loaded;

enum { ENGLISH, GERMAN };

typedef struct {
    tinyasr_models *packs[2];
    TinylidModel *languages;
    // Where the two are among the languages it knows.
    uint32_t places[2];
    tinyasr_session *session;
    // What the session said last. It belongs to the session.
    const char *said;
} Tiny;

static int32_t refuse(const char *reason, char *why, size_t room) {
    snprintf(why, room, "%s", reason);
    return 1;
}

static bool copied(char out[4096], const char *text, size_t length) {
    if (length >= 4096 || memchr(text, 0, length)) return false;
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
    if (!copied(file, path, length)) return refuse("its path cannot be used", why, room);
#define FIND(name) \
    if (!(lib.name = (typeof(name) *)thalvi_onnx_symbol(file, #name))) return refuse("the system could not load it", why, room);
    CALLS(FIND)
    loaded = true;
    return 0;
}

void thalvi_tiny_close(uint64_t handle) {
    Tiny *t = (Tiny *)handle;
    lib.tinyasr_session_free(t->session);
    for (int i = 0; i < 2; ++i) lib.tinyasr_free(t->packs[i]);
    lib.tinylid_free(t->languages);
    free(t);
    thalvi_onnx_trim();
}

// Reads both packs, the voice detector, which is wanted as a path and as its bytes, and the model that tells the language.
int32_t thalvi_tiny_open(const char *english, size_t english_length, const char *german, size_t german_length, const char *voice, size_t voice_length,
                         const uint8_t *voice_bytes, size_t voice_size, const uint8_t *languages, size_t languages_size, uint64_t *handle, char *why, size_t room) {
    char packs[2][4096], detector[4096];
    Tiny *t = calloc(1, sizeof *t);
    if (!t) return refuse("there is not enough memory", why, room);
    int32_t failed = copied(packs[ENGLISH], english, english_length) && copied(packs[GERMAN], german, german_length) && copied(detector, voice, voice_length)
                         ? 0 : refuse("its path cannot be used", why, room);
    for (int i = 0; i < 2 && !failed; ++i) failed = !(t->packs[i] = lib.tinyasr_load_file(packs[i], detector, why, room));
    if (!failed && (!(t->languages = lib.tinylid_load(languages, languages_size)) || lib.tinylid_set_vad(t->languages, voice_bytes, voice_size)))
        failed = refuse("its model for languages is damaged", why, room);
    if (!failed) {
        int found = 0;
        for (uint32_t i = 0; i < lib.tinylid_num_languages(t->languages); ++i)
            for (int k = 0; k < 2; ++k)
                if (!strcmp(lib.tinylid_language(t->languages, i), k == GERMAN ? "de" : "en")) t->places[k] = i, ++found;
        if (found != 2) failed = refuse("its model for languages lacks English or German", why, room);
    }
    if (failed) {
        thalvi_tiny_close((uint64_t)t);
        return 1;
    }
    *handle = (uint64_t)t;
    return 0;
}

// Begins to hear German or English, and ends what was heard before. `words` are favoured, one to a line.
int32_t thalvi_tiny_begin(uint64_t handle, int32_t german, const char *words, size_t length, char *why, size_t room) {
    Tiny *t = (Tiny *)handle;
    char *text = calloc(length + 1, 1);
    if (!text) return refuse("there is not enough memory", why, room);
    if (length) memcpy(text, words, length);
    lib.tinyasr_session_free(t->session);
    t->said = nullptr;
    // Beam 0 is the default, 4. With `low_cpu`, a sentence that goes straight on into the next would be final from a greedy
    // search, which does not know the favoured words.
    t->session = lib.tinyasr_session_new(t->packs[german ? GERMAN : ENGLISH], german ? "de" : "en", thalvi_seconds, 0, 0, why, room);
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
    int64_t heard = room < count ? 0 : lib.tinylid_speech(((Tiny *)handle)->languages, samples, count, out);
    return heard > 0 ? (uint64_t)heard : 0;
}

// How likely this speech is German and not English.
float thalvi_tiny_german(uint64_t handle, const float *speech, size_t count) {
    Tiny *t = (Tiny *)handle;
    float likely[2] = {0.5f, 0.5f};
    float *all = malloc(lib.tinylid_num_languages(t->languages) * sizeof *all);
    if (all && count && !lib.tinylid_predict(t->languages, speech, count, 16000, 0, all))
        for (int i = 0; i < 2; ++i) likely[i] = all[t->places[i]] + 1e-9f;
    free(all);
    return likely[GERMAN] / (likely[GERMAN] + likely[ENGLISH]);
}
