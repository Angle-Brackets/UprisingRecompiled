//! Rootless Android Adreno / Turnip custom Vulkan driver loading via vendored
//! `libadrenotools` (`bylaws/libadrenotools` + `liblinkernsbypass`).
//!
//! Only the FFI and embedded 16 KB-aligned hook `.so` binaries are compiled on
//! `target_os = "android"` + `target_arch = "aarch64"`; pure-Rust path helpers
//! compile everywhere so they can be unit-tested on the host.

use std::path::{Path, PathBuf};

/// Ensures a directory path string ends with `/` as required by `adrenotools_open_libvulkan`,
/// which joins `customDriverDir` and `customDriverName` directly.
#[cfg_attr(not(any(all(target_os = "android", target_arch = "aarch64"), test)), allow(dead_code))]
pub(crate) fn ensure_trailing_slash(dir: &Path) -> String {
    let mut s = dir.to_string_lossy().into_owned();
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Returns `true` when `path` resides on Android external/shared storage (which is
/// mounted `noexec` and cannot be `dlopen`ed on Android 10+).
#[cfg_attr(not(any(all(target_os = "android", target_arch = "aarch64"), test)), allow(dead_code))]
pub(crate) fn is_external_storage_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with("/storage/")
        || s.starts_with("/sdcard/")
        || s.starts_with("/mnt/sdcard/")
        || s.starts_with("/mnt/user/")
}

/// Splits a custom driver `.so` path into `(parent_dir, file_name)`.
#[cfg_attr(not(any(all(target_os = "android", target_arch = "aarch64"), test)), allow(dead_code))]
pub(crate) fn split_driver_dir_and_name(driver_path: &Path) -> Result<(PathBuf, String), String> {
    let file_name = driver_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| format!("invalid custom driver filename: {}", driver_path.display()))?
        .to_owned();
    let parent = driver_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("custom driver path has no parent directory: {}", driver_path.display()))?
        .to_path_buf();
    Ok((parent, file_name))
}

/// Checks whether a directory already contains both `libadrenotools` hook libraries.
#[cfg_attr(not(any(all(target_os = "android", target_arch = "aarch64"), test)), allow(dead_code))]
pub(crate) fn hook_dir_has_libs(dir: &Path) -> bool {
    dir.join("libhook_impl.so").is_file() && dir.join("libmain_hook.so").is_file()
}

#[cfg(all(target_os = "android", target_arch = "aarch64"))]
mod imp {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::Mutex;

    use ash::vk;

    use super::{
        ensure_trailing_slash, hook_dir_has_libs, is_external_storage_path, split_driver_dir_and_name,
    };

    const RTLD_NOW: c_int = 2;
    const ADRENOTOOLS_DRIVER_CUSTOM: c_int = 1 << 0;

    // 16 KB ELF LOAD-aligned hook libraries compiled by `build.rs`.
    static HOOK_IMPL_SO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libhook_impl.so"));
    static MAIN_HOOK_SO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libmain_hook.so"));

    struct CachedHandle {
        driver_dir: String,
        driver_name: String,
        handle: usize,
    }

    static OPENED_HANDLE: Mutex<Option<CachedHandle>> = Mutex::new(None);

    extern "C" {
        fn adrenotools_open_libvulkan(
            dlopen_mode: c_int,
            feature_flags: c_int,
            tmp_lib_dir: *const c_char,
            hook_lib_dir: *const c_char,
            custom_driver_dir: *const c_char,
            custom_driver_name: *const c_char,
            file_redirect_dir: *const c_char,
            user_mapping_handle: *mut *mut c_void,
        ) -> *mut c_void;

        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    fn set_readonly_exec(path: &Path) {
        // Android 14+ Safer Dynamic Code Loading rejects writable `.so` files in app data dirs.
        // Mode 0o555 (`r-xr-xr-x`) clears all write bits while remaining readable/executable.
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o555));
    }

    fn write_so_atomically(dest: &Path, bytes: &[u8]) -> Result<(), String> {
        if let Ok(existing) = fs::read(dest) {
            if existing == bytes {
                set_readonly_exec(dest);
                return Ok(());
            }
        }
        let tmp = dest.with_extension("so.tmp");
        let _ = fs::remove_file(&tmp);
        fs::write(&tmp, bytes)
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        set_readonly_exec(&tmp);
        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        fs::rename(&tmp, dest).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to stage {}: {e}", dest.display())
        })?;
        set_readonly_exec(dest);
        Ok(())
    }

    fn materialize_hook_libs(base_dir: &Path) -> Result<PathBuf, String> {
        let hook_dir = base_dir.join("adrenotools_hooks");
        fs::create_dir_all(&hook_dir)
            .map_err(|e| format!("failed to create hook dir {}: {e}", hook_dir.display()))?;
        write_so_atomically(&hook_dir.join("libhook_impl.so"), HOOK_IMPL_SO)?;
        write_so_atomically(&hook_dir.join("libmain_hook.so"), MAIN_HOOK_SO)?;
        Ok(hook_dir)
    }

    fn resolve_hook_lib_dir(
        native_lib_dir: Option<&Path>,
        driver_tmp_dir: Option<&Path>,
        driver_dir: &Path,
    ) -> Result<PathBuf, String> {
        if let Some(native_dir) = native_lib_dir {
            if hook_dir_has_libs(native_dir) {
                return Ok(native_dir.to_path_buf());
            }
        }
        // When `useLegacyPackaging = false` (16 KB Android 15 APK alignment), `nativeLibraryDir`
        // does not contain extracted `.so` files. Materialize the embedded 16 KB-aligned hook
        // libraries into internal app storage with read-only permissions (0o555).
        let base_dir = driver_tmp_dir
            .filter(|p| !is_external_storage_path(p))
            .or_else(|| driver_dir.parent().filter(|p| !is_external_storage_path(p)))
            .or_else(|| (!is_external_storage_path(driver_dir)).then_some(driver_dir))
            .ok_or_else(|| {
                "no executable internal directory available for libadrenotools hook libraries"
                    .to_owned()
            })?;
        materialize_hook_libs(base_dir)
    }

    fn prepare_executable_driver(
        driver_path: &Path,
        driver_tmp_dir: Option<&Path>,
    ) -> Result<(PathBuf, String), String> {
        if !driver_path.is_file() {
            return Err(format!("custom driver file not found: {}", driver_path.display()));
        }
        let (src_dir, driver_name) = split_driver_dir_and_name(driver_path)?;

        if is_external_storage_path(&src_dir) {
            let internal_base = driver_tmp_dir
                .filter(|p| !is_external_storage_path(p))
                .ok_or_else(|| {
                    format!(
                        "custom driver {} is on non-executable external storage and no internal driver dir is configured",
                        driver_path.display()
                    )
                })?;
            let staged_dir = internal_base.join("staged");
            fs::create_dir_all(&staged_dir)
                .map_err(|e| format!("failed to create staged driver dir {}: {e}", staged_dir.display()))?;

            // Stage the main driver and any sibling `.so` files from the same directory.
            if let Ok(entries) = fs::read_dir(&src_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("so"))
                    {
                        if let Some(name) = path.file_name() {
                            if let Ok(bytes) = fs::read(&path) {
                                let _ = write_so_atomically(&staged_dir.join(name), &bytes);
                            }
                        }
                    }
                }
            }
            let staged_main = staged_dir.join(&driver_name);
            if !staged_main.is_file() {
                let bytes = fs::read(driver_path)
                    .map_err(|e| format!("failed to read custom driver {}: {e}", driver_path.display()))?;
                write_so_atomically(&staged_main, &bytes)?;
            }
            return Ok((staged_dir, driver_name));
        }

        // Ensure the driver and any companion `.so` files in its internal subdir are read-only
        // so Android 14/15 DCL permits `dlopen` inside the adrenotools driver namespace.
        if let Ok(entries) = fs::read_dir(&src_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("so"))
                {
                    set_readonly_exec(&path);
                }
            }
        }
        set_readonly_exec(driver_path);
        Ok((src_dir, driver_name))
    }

    fn entry_from_handle(handle: *mut c_void) -> Result<ash::Entry, String> {
        let static_fn = ash::StaticFn::load_checked(|name| {
            // SAFETY: `handle` is a live `dlopen` handle returned by `adrenotools_open_libvulkan`,
            // and `name` is a valid NUL-terminated C string.
            unsafe { dlsym(handle, name.as_ptr()) }
        })
        .map_err(|e| format!("libadrenotools Vulkan handle missing entry point: {e}"))?;

        // SAFETY: `static_fn` holds a live `vkGetInstanceProcAddr` from `libvulkan.so`, and
        // the `dlopen` handle is kept open for the lifetime of the process in `OPENED_HANDLE`.
        Ok(unsafe { ash::Entry::from_static_fn(static_fn) })
    }

    fn probe_custom_vulkan_entry(entry: &ash::Entry) -> Result<String, String> {
        let app_info = vk::ApplicationInfo::default()
            .application_name(c"ZakuroProbe")
            .api_version(vk::API_VERSION_1_1);
        let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);
        // SAFETY: temporary minimal Vulkan 1.1 instance used strictly to verify the
        // adrenotools-loaded driver enumerates at least one physical device.
        let instance = unsafe { entry.create_instance(&create_info, None) }
            .map_err(|e| format!("custom driver vkCreateInstance probe failed: {e:?}"))?;

        let probe_result = (|| -> Result<String, String> {
            let devices = unsafe { instance.enumerate_physical_devices() }
                .map_err(|e| format!("custom driver vkEnumeratePhysicalDevices failed: {e:?}"))?;
            let Some(&first) = devices.first() else {
                return Err("custom driver enumerated 0 physical Vulkan devices".to_owned());
            };
            let props = unsafe { instance.get_physical_device_properties(first) };
            let name = props
                .device_name_as_c_str()
                .ok()
                .and_then(|c| c.to_str().ok())
                .unwrap_or("unknown GPU")
                .to_owned();
            Ok(name)
        })();

        // SAFETY: no child objects were created from `instance`.
        unsafe { instance.destroy_instance(None) };
        probe_result
    }

    pub(crate) fn open_custom_vulkan(
        driver_path: &Path,
        native_lib_dir: Option<&Path>,
        driver_tmp_dir: Option<&Path>,
    ) -> Result<ash::Entry, String> {
        let (driver_dir_path, driver_name) = prepare_executable_driver(driver_path, driver_tmp_dir)?;
        let driver_dir_str = ensure_trailing_slash(&driver_dir_path);

        if let Ok(guard) = OPENED_HANDLE.lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.driver_dir == driver_dir_str && cached.driver_name == driver_name {
                    return entry_from_handle(cached.handle as *mut c_void);
                }
            }
        }

        let hook_dir_path = resolve_hook_lib_dir(native_lib_dir, driver_tmp_dir, &driver_dir_path)?;
        let hook_dir_c = CString::new(hook_dir_path.to_string_lossy().as_ref())
            .map_err(|_| "hookLibDir contains interior NUL".to_owned())?;
        let driver_dir_c = CString::new(driver_dir_str.as_str())
            .map_err(|_| "customDriverDir contains interior NUL".to_owned())?;
        let driver_name_c = CString::new(driver_name.as_str())
            .map_err(|_| "customDriverName contains interior NUL".to_owned())?;
        let tmp_dir_c = driver_tmp_dir
            .filter(|p| !is_external_storage_path(p))
            .and_then(|p| CString::new(p.to_string_lossy().as_ref()).ok());

        log::info!(
            "adrenotools_open_libvulkan: driver_dir='{}' driver_name='{}' hook_dir='{}'",
            driver_dir_str,
            driver_name,
            hook_dir_path.display()
        );

        // SAFETY: all C string pointers are valid NUL-terminated UTF-8 paths; `adrenotools`
        // creates an isolated linker namespace and loads `/system/lib64/libvulkan.so` hooked
        // to resolve the custom Turnip/Adreno ICD from `driver_dir`.
        let handle = unsafe {
            adrenotools_open_libvulkan(
                RTLD_NOW,
                ADRENOTOOLS_DRIVER_CUSTOM,
                tmp_dir_c.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                hook_dir_c.as_ptr(),
                driver_dir_c.as_ptr(),
                driver_name_c.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
            )
        };

        if handle.is_null() {
            let err_msg = unsafe {
                let ptr = dlerror();
                if ptr.is_null() {
                    "adrenotools_open_libvulkan returned null".to_owned()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            };
            return Err(err_msg);
        }

        let entry = entry_from_handle(handle)?;
        let gpu_name = probe_custom_vulkan_entry(&entry)?;
        log::info!("libadrenotools custom Vulkan driver active on GPU: {gpu_name}");

        if let Ok(mut guard) = OPENED_HANDLE.lock() {
            *guard = Some(CachedHandle {
                driver_dir: driver_dir_str,
                driver_name,
                handle: handle as usize,
            });
        }

        Ok(entry)
    }
}

#[cfg(all(target_os = "android", not(target_arch = "aarch64")))]
mod imp {
    use std::path::Path;

    pub(crate) fn open_custom_vulkan(
        _driver_path: &Path,
        _native_lib_dir: Option<&Path>,
        _driver_tmp_dir: Option<&Path>,
    ) -> Result<ash::Entry, String> {
        Err("libadrenotools custom Vulkan driver loading is only supported on arm64-v8a".to_owned())
    }
}

#[cfg(target_os = "android")]
pub(crate) use imp::open_custom_vulkan;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        ensure_trailing_slash, hook_dir_has_libs, is_external_storage_path,
        split_driver_dir_and_name,
    };

    #[test]
    fn trailing_slash_is_normalized_for_adrenotools() {
        assert_eq!(
            ensure_trailing_slash(Path::new("/data/user/0/pkg/files/drivers/active")),
            "/data/user/0/pkg/files/drivers/active/"
        );
        assert_eq!(
            ensure_trailing_slash(Path::new("/data/user/0/pkg/files/drivers/active/")),
            "/data/user/0/pkg/files/drivers/active/"
        );
    }

    #[test]
    fn detects_external_noexec_storage_paths() {
        assert!(is_external_storage_path(Path::new(
            "/storage/emulated/0/Android/data/io.github.anglebrackets.uprisingrecompiled/files/drivers/libvulkan_custom.so"
        )));
        assert!(is_external_storage_path(Path::new("/sdcard/Download/turnip.so")));
        assert!(!is_external_storage_path(Path::new(
            "/data/user/0/io.github.anglebrackets.uprisingrecompiled/files/drivers/active/vulkan.ad07xx.so"
        )));
    }

    #[test]
    fn splits_driver_directory_and_soname() {
        let (dir, name) = split_driver_dir_and_name(Path::new(
            "/data/user/0/pkg/files/drivers/active/vulkan.ad07xx.so",
        ))
        .expect("valid driver path");
        assert_eq!(dir, PathBuf::from("/data/user/0/pkg/files/drivers/active"));
        assert_eq!(name, "vulkan.ad07xx.so");
        assert!(split_driver_dir_and_name(Path::new("vulkan.ad07xx.so")).is_err());
    }

    #[test]
    fn hook_dir_detection_requires_both_hook_sos() {
        let tmp = std::env::temp_dir().join(format!(
            "zakuro_adrenotools_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        assert!(!hook_dir_has_libs(&tmp));

        std::fs::write(tmp.join("libhook_impl.so"), b"stub").expect("write hook_impl");
        assert!(!hook_dir_has_libs(&tmp));

        std::fs::write(tmp.join("libmain_hook.so"), b"stub").expect("write main_hook");
        assert!(hook_dir_has_libs(&tmp));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
