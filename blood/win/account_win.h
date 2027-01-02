// This account and nobody else.
#pragma once
#include <windows.h>
#include <sddl.h>

typedef union {
    TOKEN_USER user;
    BYTE room[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE];
} account_t;

// Who runs `process`.
static inline bool account_of(HANDLE process, account_t *who) {
    HANDLE token;
    DWORD size;
    if (!OpenProcessToken(process, TOKEN_QUERY, &token)) return false;
    bool known = GetTokenInformation(token, TokenUser, who, sizeof *who, &size);
    CloseHandle(token);
    return known;
}

// Access for this account and nobody else, administrators included; the caller frees it with `LocalFree`.
static inline PSECURITY_DESCRIPTOR only_me(void) {
    account_t me;
    LPWSTR sid = nullptr;
    PSECURITY_DESCRIPTOR access = nullptr;
    if (!account_of(GetCurrentProcess(), &me) || !ConvertSidToStringSidW(me.user.User.Sid, &sid)) return nullptr;
    wchar_t rule[256];
    wsprintfW(rule, L"D:P(A;;GA;;;%s)", sid);
    ConvertStringSecurityDescriptorToSecurityDescriptorW(rule, SDDL_REVISION_1, &access, nullptr);
    LocalFree(sid);
    return access;
}

// A number for each data folder, so that a second program with its own folder has names of its own.
static inline uint64_t folder_number(const char *folder, size_t length) {
    uint64_t hash = 0xcbf29ce484222325;
    for (size_t i = 0; i < length; i++) hash = (hash ^ (uint8_t)folder[i]) * 0x100000001b3;
    return hash;
}
