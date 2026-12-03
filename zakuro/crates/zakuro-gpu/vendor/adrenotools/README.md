# Vendored libadrenotools + liblinkernsbypass (Minimal Custom Vulkan Driver Subset)

Vendored from:
- `bylaws/libadrenotools` @ `8fae8ce254dfc1344527e05301e43f37dea2df80` (BSD 2-Clause, see `LICENSE`)
- `bylaws/liblinkernsbypass` @ `aa3975893d83ef1bc84c321ec60c65fbf1287887` (BSD 2-Clause, see `lib/linkernsbypass/LICENSE`)

This subset includes only the BSD 2-Clause custom Vulkan driver loading components
(`adrenotools_open_libvulkan`, `libhook_impl.so`, `libmain_hook.so`, and `linkernsbypass`)
needed to load Qualcomm Adreno Turnip `.so` drivers on non-rooted Android `arm64-v8a`
(API 30+, 4 KB and 16 KB page sizes).

Local reliability fixes applied:
- `lib/linkernsbypass/android_linker_ns.cpp`: pass `loader_dlopen` (not `&loader_dlopen`) to
  `mprotect` with `PROT_READ | PROT_EXEC` so ARMv8.5+ BTI pages are handled without marking
  the stack RWX, and close `libTargetFd` if `elf_soname_patch` fails.
- `lib/linkernsbypass/elf_soname_patcher.cpp`: check `MAP_FAILED` and `libFd < 0`, and
  `munmap` the mapping before returning.
- `src/driver.cpp` & `src/hook/hook_impl.cpp`: omit unused KGSL GPU-mapping/turbo helpers
  so no `kgsl.h` kernel UAPI header is required; normalize `customDriverDir` trailing slash
  and log clear Android diagnostics on failure paths.
