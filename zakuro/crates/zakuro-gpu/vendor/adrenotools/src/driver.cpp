// SPDX-License-Identifier: BSD-2-Clause
// Copyright © 2021 Billy Laws

#include <string>
#include <string_view>
#include <sys/stat.h>
#include <dlfcn.h>
#include <android/api-level.h>
#include <android/log.h>
#include <android_linker_ns.h>
#include "hook/hook_impl_params.h"
#include <adrenotools/driver.h>

#define TAG "adrenotools"
#define LOGW(fmt, ...) __android_log_print(ANDROID_LOG_WARN, TAG, fmt, ##__VA_ARGS__)

void *adrenotools_open_libvulkan(int dlopenFlags, int featureFlags, const char *tmpLibDir, const char *hookLibDir, const char *customDriverDir, const char *customDriverName, const char *fileRedirectDir, void **userMappingHandle) {
    // Bail out if linkernsbypass failed to load, this probably means we're on api < 28
    if (!linkernsbypass_load_status()) {
        LOGW("adrenotools_open_libvulkan: linkernsbypass failed to initialize");
        return nullptr;
    }

    // Always use memfd on Q+ since it's guaranteed to work
    if (android_get_device_api_level() >= 29)
        tmpLibDir = nullptr;

    // Verify that params for specific features are only passed if they are enabled
    if (!(featureFlags & ADRENOTOOLS_DRIVER_FILE_REDIRECT) && fileRedirectDir)
        return nullptr;

    if (!(featureFlags & ADRENOTOOLS_DRIVER_CUSTOM) && (customDriverDir || customDriverName))
        return nullptr;

    if (featureFlags & ADRENOTOOLS_DRIVER_GPU_MAPPING_IMPORT) {
        LOGW("adrenotools_open_libvulkan: ADRENOTOOLS_DRIVER_GPU_MAPPING_IMPORT is not enabled in this build");
        return nullptr;
    }

    if (userMappingHandle)
        return nullptr;

    if (!hookLibDir || !hookLibDir[0]) {
        LOGW("adrenotools_open_libvulkan: missing hookLibDir");
        return nullptr;
    }

    // Verify that params for enabled features are correct
    struct stat buf{};
    std::string normalizedDriverDir;

    if (featureFlags & ADRENOTOOLS_DRIVER_CUSTOM) {
        if (!customDriverName || !customDriverName[0] || !customDriverDir || !customDriverDir[0])
            return nullptr;

        normalizedDriverDir = customDriverDir;
        if (normalizedDriverDir.back() != '/')
            normalizedDriverDir.push_back('/');

        const std::string fullDriverPath = normalizedDriverDir + customDriverName;
        if (stat(fullDriverPath.c_str(), &buf) != 0) {
            LOGW("adrenotools_open_libvulkan: custom driver not found at %s", fullDriverPath.c_str());
            return nullptr;
        }
    }

    // Verify that params for enabled features are correct
    if (featureFlags & ADRENOTOOLS_DRIVER_FILE_REDIRECT) {
        if (!fileRedirectDir)
            return nullptr;

        if (stat(fileRedirectDir, &buf) != 0)
            return nullptr;
    }

    // Create a namespace that can isolate our hook from the classloader namespace
    auto hookNs{android_create_namespace("adrenotools-libvulkan", hookLibDir, nullptr, ANDROID_NAMESPACE_TYPE_SHARED, nullptr, nullptr)};
    if (!hookNs) {
        LOGW("adrenotools_open_libvulkan: android_create_namespace failed for hookLibDir=%s", hookLibDir);
        return nullptr;
    }

    // Link it to the default namespace so the hook can use libandroid etc
    if (!linkernsbypass_link_namespace_to_default_all_libs(hookNs)) {
        LOGW("adrenotools_open_libvulkan: linkernsbypass_link_namespace_to_default_all_libs failed");
        return nullptr;
    }

    // Preload the hook implementation, otherwise we get a weird issue where despite being in NEEDED of the hook lib the hook's symbols will overwrite ours and cause an infinite loop
    auto hookImpl{linkernsbypass_namespace_dlopen("libhook_impl.so", RTLD_NOW, hookNs)};
    if (!hookImpl) {
        LOGW("adrenotools_open_libvulkan: failed to load libhook_impl.so from %s: %s", hookLibDir, dlerror());
        return nullptr;
    }

    // Pass parameters to the hook implementation
    auto initHookParam{reinterpret_cast<void (*)(const void *)>(dlsym(hookImpl, "init_hook_param"))};
    if (!initHookParam) {
        LOGW("adrenotools_open_libvulkan: init_hook_param missing in libhook_impl.so");
        return nullptr;
    }

    const char *driverDirPtr = normalizedDriverDir.empty() ? customDriverDir : normalizedDriverDir.c_str();
    initHookParam(new HookImplParams(featureFlags, tmpLibDir, hookLibDir, driverDirPtr, customDriverName, fileRedirectDir, nullptr));

    // Load the libvulkan hook into the isolated namespace
    if (!linkernsbypass_namespace_dlopen("libmain_hook.so", RTLD_GLOBAL, hookNs)) {
        LOGW("adrenotools_open_libvulkan: failed to load libmain_hook.so from %s: %s", hookLibDir, dlerror());
        return nullptr;
    }

    void *vkHandle = linkernsbypass_namespace_dlopen_unique("/system/lib64/libvulkan.so", tmpLibDir, dlopenFlags, hookNs);
    if (!vkHandle) {
        LOGW("adrenotools_open_libvulkan: failed to open unique /system/lib64/libvulkan.so: %s", dlerror());
    }
    return vkHandle;
}
