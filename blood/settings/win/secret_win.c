// The user's API keys in the Windows Credential Manager, named and written as Thalvi does it, so that both find them. The
// dictating program has this file too.
#include <windows.h>
#include <stdint.h>
#include <wincred.h>
#include <wchar.h>

enum { NONE = -1, UNAVAILABLE = -2, REFUSED = -3 };
enum { ROOM = 512 };

// The credential of `account`, such as `writing.thalvi`, with its user name.
static bool name_of(const char *account, size_t length, wchar_t target[ROOM], wchar_t user[ROOM]) {
    int n = length < ROOM / 2 ? MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, account, (int)length, user, ROOM - 1) : 0;
    if (n <= 0) return false;
    user[n] = 0;
    return swprintf(target, ROOM, L"%ls.thalvi", user) > 0;
}

static int32_t meaning(DWORD error) {
    if (error == ERROR_NOT_FOUND) return NONE;
    return error == ERROR_NO_SUCH_LOGON_SESSION ? UNAVAILABLE : REFUSED;
}

// Copies the key of `account` as UTF-8 and returns its length, or one of the above. Windows never asks the user.
int64_t thalvi_secret_get(const char *account, size_t length, int32_t, uint8_t *out, size_t room) {
    wchar_t target[ROOM], user[ROOM];
    CREDENTIALW *found;
    if (!name_of(account, length, target, user)) return REFUSED;
    if (!CredReadW(target, CRED_TYPE_GENERIC, 0, &found)) return meaning(GetLastError());
    int n = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, (const wchar_t *)found->CredentialBlob, (int)(found->CredentialBlobSize / sizeof(wchar_t)),
        (char *)out, (int)room, nullptr, nullptr);
    SecureZeroMemory(found->CredentialBlob, found->CredentialBlobSize);
    CredFree(found);
    return n > 0 ? n : REFUSED;
}

int32_t thalvi_secret_set(const char *account, size_t length, const char *key, size_t key_length) {
    wchar_t target[ROOM], user[ROOM], secret[CRED_MAX_CREDENTIAL_BLOB_SIZE / sizeof(wchar_t)];
    if (!name_of(account, length, target, user) || key_length > ARRAYSIZE(secret)) return REFUSED;
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, key, (int)key_length, secret, ARRAYSIZE(secret));
    if (n <= 0) return REFUSED;
    CREDENTIALW credential = {.Type = CRED_TYPE_GENERIC, .TargetName = target, .UserName = user, .Persist = CRED_PERSIST_ENTERPRISE,
        .CredentialBlob = (BYTE *)secret, .CredentialBlobSize = (DWORD)n * sizeof(wchar_t)};
    int32_t result = CredWriteW(&credential, 0) ? 0 : meaning(GetLastError());
    SecureZeroMemory(secret, sizeof secret);
    return result;
}

// Windows never asks the user, so nothing waits.
void thalvi_secret_stop(void) {}

// One that is gone already is fine.
int32_t thalvi_secret_delete(const char *account, size_t length) {
    wchar_t target[ROOM], user[ROOM];
    if (!name_of(account, length, target, user)) return REFUSED;
    if (CredDeleteW(target, CRED_TYPE_GENERIC, 0)) return 0;
    int32_t result = meaning(GetLastError());
    return result == NONE ? 0 : result;
}
