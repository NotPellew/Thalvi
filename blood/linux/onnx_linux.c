#include <dlfcn.h>
#include <malloc.h>
#include <stdlib.h>
#include <string.h>
#include "../onnx/library.h"

char *thalvi_onnx_path(const char *path, size_t length) {
    return !length || memchr(path, 0, length) ? nullptr : strndup(path, length);
}

void *thalvi_onnx_symbol(const char *file, const char *name) {
    void *library = dlopen(file, RTLD_NOW | RTLD_LOCAL);
    return library ? dlsym(library, name) : nullptr;
}

void thalvi_onnx_trim(void) { malloc_trim(0); }
