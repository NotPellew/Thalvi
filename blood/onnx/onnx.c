// Runs the networks of the speech models on ONNX Runtime, which is loaded when a model first needs it. include/
// holds the headers of its release 1.31.0, unchanged but for their line endings.
//
// Every function may be called from any thread, but only one at a time may use the same network. A function that can fail
// returns 0 when it worked, and else writes why into `why`.
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "library.h"

enum { MOST_VALUES = 8 };

typedef struct {
    OrtSession *session;
    size_t inputs, outputs;
    char *input_names[MOST_VALUES], *output_names[MOST_VALUES];
    // What the last run of an encoder gave.
    OrtValue *encoded;
} Network;

static const OrtApi *api;
static OrtEnv *env;
static OrtMemoryInfo *memory;
static OrtAllocator *allocator;

// The options of the session being created, for thalvi_onnx_stop to cancel it.
static OrtSessionOptions *loading;
static bool stopped;
static atomic_flag busy = ATOMIC_FLAG_INIT;

static void lock(void) { while (atomic_flag_test_and_set_explicit(&busy, memory_order_acquire)) {} }
static void unlock(void) { atomic_flag_clear_explicit(&busy, memory_order_release); }

static int32_t refuse(const char *reason, char *why, size_t room) {
    snprintf(why, room, "%s", reason);
    return 1;
}

static int32_t check(OrtStatus *status, char *why, size_t room) {
    if (!status) return 0;
    refuse(api->GetErrorMessage(status), why, room);
    api->ReleaseStatus(status);
    return 1;
}

static int32_t start(const char *path, size_t length, char *why, size_t room) {
    if (env) return 0;
    char file[4096];
    if (!length || length >= sizeof file) return refuse("its path is too long", why, room);
    memcpy(file, path, length);
    file[length] = 0;
    const OrtApiBase *(ORT_API_CALL *base)(void) = (const OrtApiBase *(ORT_API_CALL *)(void))thalvi_onnx_symbol(file, "OrtGetApiBase");
    if (!base) return refuse("the system could not load it", why, room);
    api = base()->GetApi(ORT_API_VERSION);
    if (!api) return refuse("it is another version", why, room);
    if (check(api->CreateEnv(ORT_LOGGING_LEVEL_ERROR, "thalvi", &env), why, room)) return 1;
    // Microsoft's own builds for Windows report usage otherwise.
    if (check(api->DisableTelemetryEvents(env), why, room) || check(api->GetAllocatorWithDefaultOptions(&allocator), why, room) ||
        check(api->CreateCpuMemoryInfo(OrtArenaAllocator, OrtMemTypeDefault, &memory), why, room)) {
        api->ReleaseEnv(env);
        env = nullptr;
        return 1;
    }
    return 0;
}

// Loads ONNX Runtime from the library at `path`; again is free.
int32_t thalvi_onnx_start(const char *path, size_t length, char *why, size_t room) {
    lock();
    int32_t failed = start(path, length, why, room);
    unlock();
    return failed;
}

void thalvi_onnx_close(uint64_t handle) {
    Network *n = (Network *)handle;
    if (n->encoded) api->ReleaseValue(n->encoded);
    if (n->session) api->ReleaseSession(n->session);
    for (size_t i = 0; i < MOST_VALUES; ++i) {
        free(n->input_names[i]);
        free(n->output_names[i]);
    }
    free(n);
    thalvi_onnx_trim();
}

static int32_t name_values(Network *n, char *why, size_t room) {
    if (check(api->SessionGetInputCount(n->session, &n->inputs), why, room) || check(api->SessionGetOutputCount(n->session, &n->outputs), why, room))
        return 1;
    if (n->inputs > MOST_VALUES || n->outputs > MOST_VALUES) return refuse("it is no speech model", why, room);
    for (size_t i = 0; i < n->inputs + n->outputs; ++i) {
        bool input = i < n->inputs;
        size_t at = input ? i : i - n->inputs;
        char *name;
        if (check(input ? api->SessionGetInputName(n->session, at, allocator, &name) : api->SessionGetOutputName(n->session, at, allocator, &name), why, room))
            return 1;
        size_t size = strlen(name) + 1;
        char *copy = malloc(size);
        if (copy) memcpy(copy, name, size);
        (void)check(api->AllocatorFree(allocator, name), why, room);
        if (!copy) return refuse("there is not enough memory", why, room);
        (input ? n->input_names : n->output_names)[at] = copy;
    }
    return 0;
}

// A graphics card, and the library with which ONNX Runtime uses it.
typedef struct {
    const char *plugin;
    size_t length;
    uint32_t vendor, device;
} Card;

// Has `options` run what it can on `card`.
static int32_t use_card(OrtSessionOptions *options, const Card *card, char *why, size_t room) {
    static bool registered;
    if (!registered) {
        ORTCHAR_T *file = thalvi_onnx_path(card->plugin, card->length);
        int32_t failed = !file ? refuse("its path cannot be used", why, room) : check(api->RegisterExecutionProviderLibrary(env, "webgpu", file), why, room);
        free(file);
        if (failed) return 1;
        registered = true;
    }
    const OrtEpDevice *const *devices;
    size_t count;
    if (check(api->GetEpDevices(env, &devices, &count), why, room)) return 1;
    for (size_t i = 0; i < count; ++i) {
        const OrtHardwareDevice *hardware = api->EpDevice_Device(devices[i]);
        if (strcmp(api->EpDevice_EpName(devices[i]), "WebGpuExecutionProvider") || api->HardwareDevice_Type(hardware) != OrtHardwareDeviceType_GPU ||
            api->HardwareDevice_VendorId(hardware) != card->vendor || api->HardwareDevice_DeviceId(hardware) != card->device)
            continue;
        // Otherwise a laptop with two may run it on the slow one.
        const char *const keys[] = {"powerPreference"}, *const values[] = {"high-performance"};
        return check(api->SessionOptionsAppendExecutionProvider_V2(options, env, &devices[i], 1, keys, values, 1), why, room) ||
               check(api->AddSessionConfigEntry(options, "session.record_ep_graph_assignment_info", "1"), why, room);
    }
    return refuse("ONNX Runtime does not find the graphics card", why, room);
}

static int32_t open_network(const char *path, size_t length, uint32_t threads, const Card *card, uint64_t *handle, uint64_t *inputs, char *why, size_t room) {
    Network *n = calloc(1, sizeof *n);
    ORTCHAR_T *file = thalvi_onnx_path(path, length);
    OrtSessionOptions *options = nullptr;
    int32_t failed = !n || !file ? refuse("its path cannot be used", why, room) : check(api->CreateSessionOptions(&options), why, room);
    failed = failed || check(api->SetIntraOpNumThreads(options, (int)threads), why, room) || check(api->SetInterOpNumThreads(options, 1), why, room);
    // Microsoft's build keeps idle threads spinning between two steps, unlike the one in Thalvi. That uses several times the
    // processor time, and takes longer when other programs are running.
    failed = failed || check(api->AddSessionConfigEntry(options, "session.intra_op.allow_spinning", "0"), why, room);
    failed = failed || (card && use_card(options, card, why, room));
    if (!failed) {
        lock();
        loading = options;
        bool stop = stopped;
        unlock();
        failed = stop ? refuse("loading was stopped", why, room) : check(api->CreateSession(env, file, options, &n->session), why, room);
        lock();
        loading = nullptr;
        unlock();
    }
    failed = failed || name_values(n, why, room);
    if (options) api->ReleaseSessionOptions(options);
    free(file);
    // Reading a network takes as much memory again as the network.
    thalvi_onnx_trim();
    if (failed) {
        if (n) thalvi_onnx_close((uint64_t)n);
        return 1;
    }
    *handle = (uint64_t)n;
    *inputs = n->inputs;
    return 0;
}

// Reads the network at `path` for `threads` threads.
int32_t thalvi_onnx_open(const char *path, size_t length, uint32_t threads, uint64_t *handle, uint64_t *inputs, char *why, size_t room) {
    return open_network(path, length, threads, nullptr, handle, inputs, why, room);
}

// Reads it for the graphics card with these numbers, which ONNX Runtime uses through the library at `plugin`.
int32_t thalvi_onnx_open_gpu(const char *path, size_t length, const char *plugin, size_t plugin_length, uint32_t vendor, uint32_t device, uint64_t *handle,
                             uint64_t *inputs, char *why, size_t room) {
    return open_network(path, length, 1, &(Card){plugin, plugin_length, vendor, device}, handle, inputs, why, room);
}

// Writes the operators that the processor runs of a network opened for a graphics card, a line each, and returns their length. `nodes` is
// how many the network has in all. Negative when that is not known.
int64_t thalvi_onnx_left(uint64_t handle, uint64_t *nodes, char *out, size_t room) {
    Network *n = (Network *)handle;
    const OrtEpAssignedSubgraph *const *parts;
    size_t count, used = 0;
    char why[8];
    *nodes = 0;
    if (check(api->Session_GetEpGraphAssignmentInfo(n->session, &parts, &count), why, sizeof why)) return -1;
    for (size_t i = 0; i < count; ++i) {
        const char *provider, *operator;
        const OrtEpAssignedNode *const *inside;
        size_t length;
        if (check(api->EpAssignedSubgraph_GetEpName(parts[i], &provider), why, sizeof why) ||
            check(api->EpAssignedSubgraph_GetNodes(parts[i], &inside, &length), why, sizeof why) || !provider)
            return -1;
        *nodes += length;
        if (strcmp(provider, "CPUExecutionProvider")) continue;
        for (size_t k = 0; k < length; ++k) {
            if (check(api->EpAssignedNode_GetOperatorType(inside[k], &operator), why, sizeof why) || !operator) return -1;
            int wrote = snprintf(out + used, room - used, "%s\n", operator);
            if (wrote < 0 || (size_t)wrote >= room - used) return -1;
            used += (size_t)wrote;
        }
    }
    return (int64_t)used;
}

// Ends the loading of a network that is under way, and refuses every later one. For any thread.
void thalvi_onnx_stop(void) {
    lock();
    stopped = true;
    if (loading) {
        OrtStatus *status = api->SessionOptionsSetLoadCancellationFlag(loading, true);
        if (status) api->ReleaseStatus(status);
    }
    unlock();
}

// The number the network's file states about itself under `key`, or -1.
int64_t thalvi_onnx_number(uint64_t handle, const char *key, size_t length) {
    Network *n = (Network *)handle;
    char name[64], why[8], *text = nullptr;
    if (length >= sizeof name) return -1;
    memcpy(name, key, length);
    name[length] = 0;
    OrtModelMetadata *about;
    if (check(api->SessionGetModelMetadata(n->session, &about), why, sizeof why)) return -1;
    int64_t number = -1;
    if (!check(api->ModelMetadataLookupCustomMetadataMap(about, allocator, name, &text), why, sizeof why) && text) {
        char *end;
        long long value = strtoll(text, &end, 10);
        while (*end == ' ' || *end == '\n' || *end == '\r') ++end;
        if (end != text && !*end && value >= 0) number = value;
        (void)check(api->AllocatorFree(allocator, text), why, sizeof why);
    }
    api->ReleaseModelMetadata(about);
    return number;
}

typedef struct {
    ONNXTensorElementDataType type;
    void *data;
    size_t bytes;
    int64_t shape[4];
    size_t rank;
} Input;

static Input floats(const float *data, size_t count) { return (Input){.type = ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, .data = (void *)data, .bytes = count * sizeof *data}; }

// Runs `n` on `inputs`, which it reads in place, and gives all its outputs, which the caller releases.
static int32_t run(Network *n, Input *inputs, size_t count, OrtValue *outputs[MOST_VALUES], char *why, size_t room) {
    if (count != n->inputs) return refuse("it takes other inputs", why, room);
    OrtValue *values[MOST_VALUES] = {};
    int32_t failed = 0;
    for (size_t i = 0; i < count && !failed; ++i) {
        Input *in = &inputs[i];
        failed = check(api->CreateTensorWithDataAsOrtValue(memory, in->data, in->bytes, in->shape, in->rank, in->type, &values[i]), why, room);
    }
    failed = failed || check(api->Run(n->session, nullptr, (const char *const *)n->input_names, (const OrtValue *const *)values, count,
                                      (const char *const *)n->output_names, n->outputs, outputs), why, room);
    for (size_t i = 0; i < count; ++i)
        if (values[i]) api->ReleaseValue(values[i]);
    return failed;
}

static void release(OrtValue *values[MOST_VALUES]) {
    for (size_t i = 0; i < MOST_VALUES; ++i)
        if (values[i]) api->ReleaseValue(values[i]);
}

// Copies the tensor `value`, which has to hold exactly `count` elements of `type`.
static int32_t copy(OrtValue *value, ONNXTensorElementDataType type, void *out, size_t count, char *why, size_t room) {
    OrtTensorTypeAndShapeInfo *info;
    if (!value) return refuse("it gives too few results", why, room);
    if (check(api->GetTensorTypeAndShape(value, &info), why, room)) return 1;
    size_t has = 0;
    ONNXTensorElementDataType kind = ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
    int32_t failed = check(api->GetTensorShapeElementCount(info, &has), why, room) || check(api->GetTensorElementType(info, &kind), why, room);
    api->ReleaseTensorTypeAndShapeInfo(info);
    if (failed) return 1;
    if (kind != type || has != count) return refuse("its results have another shape", why, room);
    void *data;
    if (check(api->GetTensorMutableData(value, &data), why, room)) return 1;
    memcpy(out, data, count * (type == ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64 ? sizeof(int64_t) : sizeof(float)));
    return 0;
}

// Keeps the first of an encoder's `outputs` for thalvi_onnx_encoded, and tells how many channels and frames it has.
static int32_t keep(Network *n, OrtValue *outputs[MOST_VALUES], uint64_t *channels, uint64_t *frames, char *why, size_t room) {
    OrtTensorTypeAndShapeInfo *info;
    int64_t shape[3] = {};
    size_t rank = 0;
    if (check(api->GetTensorTypeAndShape(outputs[0], &info), why, room)) return 1;
    int32_t failed = check(api->GetDimensionsCount(info, &rank), why, room) ||
                     (rank != 3 ? refuse("its results have another shape", why, room) : check(api->GetDimensions(info, shape, 3), why, room));
    api->ReleaseTensorTypeAndShapeInfo(info);
    if (failed) return 1;
    if (n->encoded) api->ReleaseValue(n->encoded);
    n->encoded = outputs[0];
    outputs[0] = nullptr;
    *channels = (uint64_t)shape[1];
    *frames = (uint64_t)shape[2];
    return 0;
}

// Runs a cache-aware encoder on `window` frames of `features`, stored bin by bin. `channel_shape` and `time_shape` hold
// three sizes each. The caches are replaced only when all went well. thalvi_onnx_encoded then has `frames`
// frames of `channels`.
int32_t thalvi_onnx_encode(uint64_t handle, const float *features, size_t values, uint64_t window, const int64_t *channel_shape, size_t channel_rank,
                           const int64_t *time_shape, size_t time_rank, float *channel, size_t channel_count, float *time, size_t time_count,
                           int64_t *cached, uint64_t *channels, uint64_t *frames, char *why, size_t room) {
    Network *n = (Network *)handle;
    if (!window || channel_rank != 3 || time_rank != 3) return refuse("its sizes make no sense", why, room);
    int64_t length = (int64_t)window;
    Input inputs[] = {floats(features, values), {ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &length, sizeof length, {1}, 1}, floats(channel, channel_count),
                      floats(time, time_count), {ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, cached, sizeof *cached, {1}, 1}};
    int64_t shapes[3][4] = {{1, (int64_t)(values / window), length},
                            {1, channel_shape[0], channel_shape[1], channel_shape[2]},
                            {1, time_shape[0], time_shape[1], time_shape[2]}};
    for (int i = 0; i < 3; ++i) memcpy(inputs[(int[]){0, 2, 3}[i]].shape, shapes[i], sizeof shapes[i]);
    inputs[0].rank = 3;
    inputs[2].rank = inputs[3].rank = 4;
    OrtValue *outputs[MOST_VALUES] = {};
    int64_t now = 0;
    int32_t failed = run(n, inputs, 5, outputs, why, room) || copy(outputs[4], ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &now, 1, why, room) ||
                     copy(outputs[2], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, channel, channel_count, why, room) ||
                     copy(outputs[3], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, time, time_count, why, room) || keep(n, outputs, channels, frames, why, room);
    if (!failed) *cached = now;
    release(outputs);
    return failed;
}

// Runs an encoder that takes a whole window: `window` frames of `features`, stored bin by bin, of which `valid` are speech, and
// the language's `prompt` unless that is negative. `count` is how many of the `frames` come from speech.
int32_t thalvi_onnx_encode_window(uint64_t handle, const float *features, size_t values, uint64_t window, uint64_t valid, int64_t prompt, uint64_t *channels,
                                  uint64_t *frames, uint64_t *count, char *why, size_t room) {
    Network *n = (Network *)handle;
    if (!window) return refuse("its sizes make no sense", why, room);
    int64_t length = (int64_t)valid, spoken = 0;
    Input inputs[] = {floats(features, values), {ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &length, sizeof length, {1}, 1},
                      {ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &prompt, sizeof prompt, {1}, 1}};
    inputs[0].rank = 3;
    inputs[0].shape[0] = 1;
    inputs[0].shape[1] = (int64_t)(values / window);
    inputs[0].shape[2] = (int64_t)window;
    OrtValue *outputs[MOST_VALUES] = {};
    int32_t failed = run(n, inputs, prompt < 0 ? 2 : 3, outputs, why, room) ||
                     copy(outputs[1], ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64, &spoken, 1, why, room) || keep(n, outputs, channels, frames, why, room);
    if (!failed) *count = spoken > 0 ? (uint64_t)spoken : 0;
    release(outputs);
    return failed;
}

// What the last run of the encoder gave, channel by channel.
int32_t thalvi_onnx_encoded(uint64_t handle, float *out, size_t count, char *why, size_t room) {
    return copy(((Network *)handle)->encoded, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, out, count, why, room);
}

// Tells the predictor the last token, and replaces its output and its two states of `layers` rows.
int32_t thalvi_onnx_predict(uint64_t handle, int32_t token, uint64_t layers, float *output, size_t output_count, float *first, size_t first_count,
                            float *second, size_t second_count, char *why, size_t room) {
    if (!layers) return refuse("its sizes make no sense", why, room);
    int32_t one = 1;
    Input inputs[] = {{ONNX_TENSOR_ELEMENT_DATA_TYPE_INT32, &token, sizeof token, {1, 1}, 2}, {ONNX_TENSOR_ELEMENT_DATA_TYPE_INT32, &one, sizeof one, {1}, 1},
                      floats(first, first_count), floats(second, second_count)};
    for (int i = 2; i < 4; ++i) {
        inputs[i].rank = 3;
        inputs[i].shape[0] = (int64_t)layers;
        inputs[i].shape[1] = 1;
        inputs[i].shape[2] = (int64_t)(first_count / layers);
    }
    OrtValue *outputs[MOST_VALUES] = {};
    int32_t failed = run((Network *)handle, inputs, 4, outputs, why, room) ||
                     copy(outputs[0], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, output, output_count, why, room) ||
                     copy(outputs[2], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, first, first_count, why, room) ||
                     copy(outputs[3], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, second, second_count, why, room);
    release(outputs);
    return failed;
}

// Scores every token, the blank last, for one encoded frame after what the predictor said.
int32_t thalvi_onnx_join(uint64_t handle, const float *frame, size_t frame_count, const float *predicted, size_t predicted_count, float *scores,
                         size_t score_count, char *why, size_t room) {
    Input inputs[] = {floats(frame, frame_count), floats(predicted, predicted_count)};
    for (int i = 0; i < 2; ++i) {
        inputs[i].rank = 3;
        inputs[i].shape[0] = inputs[i].shape[2] = 1;
        inputs[i].shape[1] = (int64_t)(i ? predicted_count : frame_count);
    }
    OrtValue *outputs[MOST_VALUES] = {};
    int32_t failed = run((Network *)handle, inputs, 2, outputs, why, room) ||
                     copy(outputs[0], ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT, scores, score_count, why, room);
    release(outputs);
    return failed;
}
