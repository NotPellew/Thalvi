// The one part of loading ONNX Runtime, TinyASR and Vulkan that differs between systems: win/onnx_win.c and linux/onnx_linux.c.
#pragma once
#include <stddef.h>
#include "include/onnxruntime_c_api.h"

// The function `name` of the library at the UTF-8 path `file`, which stays loaded; null when there is none.
void *thalvi_onnx_symbol(const char *file, const char *name);

// The function `name` of the system's Vulkan; null where there is none.
void *thalvi_vulkan_symbol(const char *name);

// `path`, `length` bytes of UTF-8, as ONNX Runtime takes it on this system. Null when it is no valid path; else free it.
ORTCHAR_T *thalvi_onnx_path(const char *path, size_t length);

// Gives the memory that was freed back to the system, where that does not happen by itself.
void thalvi_onnx_trim(void);

// Seconds of a clock that only goes forward.
double thalvi_seconds(void);
