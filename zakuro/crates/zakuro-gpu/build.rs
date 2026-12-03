//! Builds vendored `libadrenotools` + `linkernsbypass` (and its 16 KB-aligned
//! `libhook_impl.so` / `libmain_hook.so` interposers) for Android `arm64-v8a`
//! when the `vulkan` feature is enabled. No-op on all other targets (including
//! host builds and Android `x86_64`, where custom drivers fall back to `ash`).

use std::env;
use std::path::{Path, PathBuf};

fn run_compiler(mut cmd: std::process::Command, label: &str) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn compiler for {label}: {e}"));
    assert!(
        status.success(),
        "compiler failed while building {label} (exit status: {status})"
    );
}

fn emit_rerun_files(root: &Path) {
    let files = [
        "include/adrenotools/driver.h",
        "include/adrenotools/priv.h",
        "src/driver.cpp",
        "src/hook/hook_impl.cpp",
        "src/hook/hook_impl.h",
        "src/hook/hook_impl_params.h",
        "src/hook/main_hook.c",
        "lib/linkernsbypass/android_linker_ns.h",
        "lib/linkernsbypass/android_linker_ns.cpp",
        "lib/linkernsbypass/elf_soname_patcher.h",
        "lib/linkernsbypass/elf_soname_patcher.cpp",
    ];
    for rel in files {
        println!("cargo:rerun-if-changed={}", root.join(rel).display());
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let has_vulkan = env::var_os("CARGO_FEATURE_VULKAN").is_some();

    if target_os != "android" || target_arch != "aarch64" || !has_vulkan {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let adrenotools_dir = manifest_dir.join("vendor/adrenotools");
    assert!(
        adrenotools_dir.join("src/driver.cpp").is_file(),
        "missing vendored libadrenotools at {}",
        adrenotools_dir.display()
    );
    emit_rerun_files(&adrenotools_dir);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let include_dir = adrenotools_dir.join("include");
    let src_dir = adrenotools_dir.join("src");
    let hook_dir = adrenotools_dir.join("src/hook");
    let lns_dir = adrenotools_dir.join("lib/linkernsbypass");

    // 1. Static `libadrenotools.a` (`driver.cpp` + `linkernsbypass`) linked into the cdylib.
    cc::Build::new()
        .cpp(true)
        .flag("-std=c++17")
        .flag("-fPIC")
        .flag("-fvisibility=hidden")
        .include(&include_dir)
        .include(&src_dir)
        .include(&lns_dir)
        .file(src_dir.join("driver.cpp"))
        .file(lns_dir.join("android_linker_ns.cpp"))
        .file(lns_dir.join("elf_soname_patcher.cpp"))
        .cpp_link_stdlib("c++_shared")
        .compile("adrenotools");

    // 2. Shared `libhook_impl.so` (16 KB ELF LOAD aligned, statically linked C++ runtime so
    //    it loads cleanly inside both the hook namespace and vendor/sphal driver namespaces).
    let hook_impl_so = out_dir.join("libhook_impl.so");
    let cxx_compiler = cc::Build::new().cpp(true).get_compiler();
    let mut hook_impl_cmd = cxx_compiler.to_command();
    hook_impl_cmd.args([
        "-std=c++17",
        "-O2",
        "-fPIC",
        "-fvisibility=hidden",
        "-shared",
        "-Wl,-soname,libhook_impl.so",
        "-Wl,-z,max-page-size=16384",
        "-Wl,-z,common-page-size=16384",
        "-Wl,--exclude-libs,ALL",
        "-Wl,-s",
        "-static-libstdc++",
    ]);
    hook_impl_cmd.arg("-I").arg(&include_dir);
    hook_impl_cmd.arg("-I").arg(&src_dir);
    hook_impl_cmd.arg("-I").arg(&lns_dir);
    hook_impl_cmd.arg(hook_dir.join("hook_impl.cpp"));
    hook_impl_cmd.arg(lns_dir.join("android_linker_ns.cpp"));
    hook_impl_cmd.arg(lns_dir.join("elf_soname_patcher.cpp"));
    hook_impl_cmd.args(["-llog", "-landroid", "-ldl"]);
    hook_impl_cmd.arg("-o").arg(&hook_impl_so);
    run_compiler(hook_impl_cmd, "libhook_impl.so");

    // 3. Shared `libmain_hook.so` (16 KB ELF LOAD aligned, `-z global` namespace interposer).
    let main_hook_so = out_dir.join("libmain_hook.so");
    let c_compiler = cc::Build::new().get_compiler();
    let mut main_hook_cmd = c_compiler.to_command();
    main_hook_cmd.args([
        "-O2",
        "-fPIC",
        "-fvisibility=hidden",
        "-shared",
        "-Wl,-z,global",
        "-Wl,-soname,libmain_hook.so",
        "-Wl,-z,max-page-size=16384",
        "-Wl,-z,common-page-size=16384",
        "-Wl,-s",
    ]);
    main_hook_cmd.arg("-I").arg(&include_dir);
    main_hook_cmd.arg("-I").arg(&hook_dir);
    main_hook_cmd.arg(hook_dir.join("main_hook.c"));
    main_hook_cmd.arg(format!("-L{}", out_dir.display()));
    main_hook_cmd.arg("-lhook_impl");
    main_hook_cmd.arg("-o").arg(&main_hook_so);
    run_compiler(main_hook_cmd, "libmain_hook.so");

    println!("cargo:rustc-link-lib=android");
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-link-lib=log");
}
