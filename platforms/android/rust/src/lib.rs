//! Android shared-library entry point for Kid Icarus: Uprising Recompiled (`GameActivity`).

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    // Re-reference `zakuro::android_bridge` so the linker keeps all JNI symbols in `.dynsym`.
    let _ = zakuro::android_bridge::data_dir();
    zakuro::run_android(app);
}
