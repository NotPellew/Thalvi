// Names the graphics cards of this computer, which decides what is downloaded before any model is. Vulkan tells the same things on both
// systems; its few structures are declared here as its specification has them, so that building needs no headers of it.
#include <string.h>
#include "library.h"

typedef struct { uint32_t type; const void *next; const char *name; uint32_t version; const char *engine; uint32_t engine_version, api; } AppInfo;
typedef struct {
    uint32_t type;
    const void *next;
    uint32_t flags;
    const AppInfo *app;
    uint32_t layers;
    const char *const *layer_names;
    uint32_t extensions;
    const char *const *extension_names;
} InstanceInfo;
// The rest are limits that nobody asks for here.
typedef struct { uint32_t api, driver, vendor, device, kind; char name[256]; uint64_t rest[256]; } Properties;
typedef struct { uint32_t type; void *next; uint32_t float16, int8; } Arithmetic;
typedef struct { uint32_t type; void *next; uint32_t storage, uniform, push, input; } Storage;
typedef struct { uint32_t type; void *next; uint32_t basic[64]; } Features;

enum { APP_INFO = 0, INSTANCE_INFO = 1, FEATURES_2 = 1000059000, ARITHMETIC = 1000082000, STORAGE_16_BIT = 1000083000, VERSION_1_1 = 1 << 22 | 1 << 12, MOST_CARDS = 8 };

typedef void *Instance, *Device;
typedef void (*Function)(void);

static Function (*finder(void))(Instance, const char *) { return (Function (*)(Instance, const char *))thalvi_vulkan_symbol("vkGetInstanceProcAddr"); }

// Loads the drivers that are here now. 0, 1 when none works, 2 without Vulkan.
int32_t thalvi_gpu_open(uint64_t *handle) {
    Function (*find)(Instance, const char *) = finder();
    int32_t (*create)(const InstanceInfo *, const void *, Instance *) = find ? (int32_t (*)(const InstanceInfo *, const void *, Instance *))find(nullptr, "vkCreateInstance") : nullptr;
    if (!create) return 2;
    Instance instance;
    if (create(&(InstanceInfo){.type = INSTANCE_INFO, .app = &(AppInfo){.type = APP_INFO, .api = VERSION_1_1}}, nullptr, &instance)) return 1;
    *handle = (uint64_t)(uintptr_t)instance;
    return 0;
}

void thalvi_gpu_close(uint64_t handle) {
    Instance instance = (Instance)(uintptr_t)handle;
    void (*destroy)(Instance, const void *) = (void (*)(Instance, const void *))finder()(instance, "vkDestroyInstance");
    if (destroy) destroy(instance, nullptr);
}

// The facts about card `index`: its kind in Vulkan's numbers (1 integrated, 2 discrete), its maker, its model, and whether it computes
// with 16-bit floats. 0 when there is one, 1 when there are no more.
int32_t thalvi_gpu_look(uint64_t handle, uint32_t index, uint32_t *kind, uint32_t *vendor, uint32_t *model, uint32_t *half, char *name, size_t room) {
    if (!room) return 1;
    Instance instance = (Instance)(uintptr_t)handle;
    Function (*find)(Instance, const char *) = finder();
    int32_t (*list)(Instance, uint32_t *, Device *) = (int32_t (*)(Instance, uint32_t *, Device *))find(instance, "vkEnumeratePhysicalDevices");
    void (*describe)(Device, Properties *) = (void (*)(Device, Properties *))find(instance, "vkGetPhysicalDeviceProperties");
    void (*ask)(Device, Features *) = (void (*)(Device, Features *))find(instance, "vkGetPhysicalDeviceFeatures2");
    Device devices[MOST_CARDS];
    uint32_t count = MOST_CARDS;
    // A positive answer says that there are more than fit.
    bool there = list && describe && list(instance, &count, devices) >= 0 && index < count;
    if (there) {
        Properties about = {};
        describe(devices[index], &about);
        // A driver older than Vulkan 1.1 does not know the question.
        if (ask && about.api >= VERSION_1_1) {
            Storage storage = {.type = STORAGE_16_BIT};
            Arithmetic arithmetic = {.type = ARITHMETIC, .next = &storage};
            ask(devices[index], &(Features){.type = FEATURES_2, .next = &arithmetic});
            *half = arithmetic.float16 && storage.storage && storage.uniform;
        } else *half = 0;
        *kind = about.kind;
        *vendor = about.vendor;
        *model = about.device;
        size_t length = strnlen(about.name, sizeof about.name);
        if (length >= room) length = room - 1;
        memcpy(name, about.name, length);
        name[length] = 0;
    }
    return there ? 0 : 1;
}
