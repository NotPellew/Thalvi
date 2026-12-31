// The user's API keys in the session's Secret Service, such as GNOME Keyring or KWallet, with the attributes Thalvi gives them,
// so that both find them. The dictating program has this file too.
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <systemd/sd-bus.h>
#include <time.h>

#define SECRETS "org.freedesktop.secrets"
#define ROOT "/org/freedesktop/secrets"
#define DEFAULT ROOT "/aliases/default"
#define SERVICE "org.freedesktop.Secret.Service"
#define ITEM "org.freedesktop.Secret.Item"
#define COLLECTION "org.freedesktop.Secret.Collection"
#define PROMPT "org.freedesktop.Secret.Prompt"
#define CONTENT "application/octet-stream"

enum { NONE = -1, UNAVAILABLE = -2, REFUSED = -3 };
// How long the user has to unlock the keyring.
enum { PROMPT_S = 60 };

typedef struct {
    sd_bus *bus;
    // Whether the keyring may ask the user something.
    bool ask;
    char session[256], item[256];
} keyring_t;

typedef enum { WAITS, GIVEN, DISMISSED } prompt_t;

// Set once the program ends.
static atomic_bool stopped;

void thalvi_secret_stop(void) {
    stopped = true;
}

static void close_keyring(keyring_t *k) {
    k->bus = sd_bus_flush_close_unref(k->bus);
}

// Connects to the keyring. The bus belongs to the user, so the keys cross it as they are.
static bool open_keyring(keyring_t *k, bool ask) {
    sd_bus_message *reply = nullptr;
    const char *session;
    *k = (keyring_t){.ask = ask};
    if (sd_bus_open_user(&k->bus) < 0) return false;
    bool opened = sd_bus_call_method(k->bus, SECRETS, ROOT, SERVICE, "OpenSession", nullptr, &reply, "sv", "plain", "s", "") >= 0
        && sd_bus_message_skip(reply, "v") >= 0 && sd_bus_message_read(reply, "o", &session) > 0 && strlen(session) < sizeof k->session;
    if (opened) strcpy(k->session, session);
    sd_bus_message_unref(reply);
    if (!opened) close_keyring(k);
    return opened;
}

static int on_completed(sd_bus_message *signal, void *out, sd_bus_error *) {
    int dismissed = 1;
    sd_bus_message_read(signal, "b", &dismissed);
    *(prompt_t *)out = dismissed ? DISMISSED : GIVEN;
    return 0;
}

static time_t seconds(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec;
}

// Lets the keyring ask the user what it needs to, such as for the password; false when it got no yes.
static bool prompted(keyring_t *k, const char *path) {
    if (strcmp(path, "/") == 0) return true;
    if (!k->ask || stopped) return false;
    prompt_t answer = WAITS;
    sd_bus_slot *slot = nullptr;
    time_t begun = seconds();
    int err = sd_bus_match_signal(k->bus, &slot, SECRETS, path, PROMPT, "Completed", on_completed, &answer);
    if (err >= 0) err = sd_bus_call_method(k->bus, SECRETS, path, PROMPT, "Prompt", nullptr, nullptr, "s", "");
    while (err >= 0 && answer == WAITS && !stopped && seconds() - begun < PROMPT_S) {
        err = sd_bus_process(k->bus, nullptr);
        if (err == 0) err = sd_bus_wait(k->bus, 200000);
    }
    sd_bus_slot_unref(slot);
    return answer == GIVEN;
}

static bool unlock(keyring_t *k, const char *path) {
    sd_bus_message *reply = nullptr;
    const char *prompt;
    bool open = sd_bus_call_method(k->bus, SECRETS, ROOT, SERVICE, "Unlock", nullptr, &reply, "ao", 1, path) >= 0
        && sd_bus_message_skip(reply, "ao") >= 0 && sd_bus_message_read(reply, "o", &prompt) > 0 && prompted(k, prompt);
    sd_bus_message_unref(reply);
    return open;
}

// Finds the item of `account` and unlocks it: 0, or one of the above.
static int32_t find(keyring_t *k, const char *account) {
    sd_bus_message *reply = nullptr;
    const char *path;
    int32_t result = REFUSED;
    if (sd_bus_call_method(k->bus, SECRETS, ROOT, SERVICE, "SearchItems", nullptr, &reply, "a{ss}", 2, "service", "thalvi", "username", account) >= 0) {
        result = NONE;
        // The unlocked ones come first, then the locked ones.
        for (int locked = 0; locked < 2 && result == NONE && sd_bus_message_enter_container(reply, 'a', "o") >= 0; locked++) {
            if (sd_bus_message_read(reply, "o", &path) > 0 && strlen(path) < sizeof k->item) {
                strcpy(k->item, path);
                result = !locked || unlock(k, k->item) ? 0 : UNAVAILABLE;
                break;
            }
            sd_bus_message_exit_container(reply);
        }
    }
    sd_bus_message_unref(reply);
    return result;
}

static bool named(const char *account, size_t length, char out[256]) {
    if (length == 0 || length >= 256 || memchr(account, 0, length)) return false;
    memcpy(out, account, length);
    out[length] = 0;
    return true;
}

// Copies the key of `account` and returns its length, or one of the above. Only if `ask`, the user may be asked to unlock it.
int64_t thalvi_secret_get(const char *account, size_t length, int32_t ask, uint8_t *out, size_t room) {
    keyring_t k;
    char name[256];
    if (!named(account, length, name)) return REFUSED;
    if (!open_keyring(&k, ask != 0)) return UNAVAILABLE;
    int64_t result = find(&k, name);
    if (result == 0) {
        sd_bus_message *reply = nullptr;
        const void *key;
        size_t size;
        result = REFUSED;
        if (sd_bus_call_method(k.bus, SECRETS, k.item, ITEM, "GetSecret", nullptr, &reply, "o", k.session) >= 0
            && sd_bus_message_enter_container(reply, 'r', "oayays") > 0 && sd_bus_message_skip(reply, "oay") >= 0
            && sd_bus_message_read_array(reply, 'y', &key, &size) > 0 && size > 0 && size <= room) {
            memcpy(out, key, size);
            result = (int64_t)size;
        }
        sd_bus_message_unref(reply);
    }
    close_keyring(&k);
    return result;
}

// Adds the secret `key` to `call`.
static int append_secret(sd_bus_message *call, const keyring_t *k, const char *key, size_t length) {
    int err = sd_bus_message_open_container(call, 'r', "oayays");
    if (err >= 0) err = sd_bus_message_append(call, "o", k->session);
    if (err >= 0) err = sd_bus_message_append_array(call, 'y', nullptr, 0);
    if (err >= 0) err = sd_bus_message_append_array(call, 'y', key, length);
    if (err >= 0) err = sd_bus_message_append(call, "s", CONTENT);
    return err >= 0 ? sd_bus_message_close_container(call) : err;
}

static int32_t create(keyring_t *k, const char *account, const char *key, size_t length) {
    sd_bus_message *call = nullptr, *reply = nullptr;
    char label[300];
    const char *item, *prompt;
    snprintf(label, sizeof label, "keyring:%s@thalvi", account);
    if (!unlock(k, DEFAULT)) return UNAVAILABLE;
    // Thalvi finds the item by the first two attributes, and tools such as `secret-tool` look for `account`.
    bool made = sd_bus_message_new_method_call(k->bus, &call, SECRETS, DEFAULT, COLLECTION, "CreateItem") >= 0
        && sd_bus_message_append(call, "a{sv}", 2, ITEM ".Label", "s", label, ITEM ".Attributes", "a{ss}", 3, "service", "thalvi",
            "username", account, "account", account) >= 0
        && append_secret(call, k, key, length) >= 0 && sd_bus_message_append(call, "b", true) >= 0
        && sd_bus_call(k->bus, call, 0, nullptr, &reply) >= 0 && sd_bus_message_read(reply, "oo", &item, &prompt) > 0 && prompted(k, prompt);
    sd_bus_message_unref(call);
    sd_bus_message_unref(reply);
    return made ? 0 : REFUSED;
}

int32_t thalvi_secret_set(const char *account, size_t length, const char *key, size_t key_length) {
    keyring_t k;
    char name[256];
    if (!named(account, length, name)) return REFUSED;
    if (!open_keyring(&k, true)) return UNAVAILABLE;
    int32_t result = find(&k, name);
    if (result == NONE) result = create(&k, name, key, key_length);
    else if (result == 0) {
        sd_bus_message *call = nullptr;
        bool written = sd_bus_message_new_method_call(k.bus, &call, SECRETS, k.item, ITEM, "SetSecret") >= 0
            && append_secret(call, &k, key, key_length) >= 0 && sd_bus_call(k.bus, call, 0, nullptr, nullptr) >= 0;
        sd_bus_message_unref(call);
        result = written ? 0 : REFUSED;
    }
    close_keyring(&k);
    return result;
}

// One that is gone already is fine.
int32_t thalvi_secret_delete(const char *account, size_t length) {
    keyring_t k;
    char name[256];
    if (!named(account, length, name)) return REFUSED;
    if (!open_keyring(&k, true)) return UNAVAILABLE;
    int32_t result = find(&k, name);
    if (result == 0) {
        sd_bus_message *reply = nullptr;
        const char *prompt;
        bool gone = sd_bus_call_method(k.bus, SECRETS, k.item, ITEM, "Delete", nullptr, &reply, "") >= 0
            && sd_bus_message_read(reply, "o", &prompt) > 0 && prompted(&k, prompt);
        sd_bus_message_unref(reply);
        result = gone ? 0 : REFUSED;
    }
    close_keyring(&k);
    return result == NONE ? 0 : result;
}
