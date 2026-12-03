//! Android shared-library entry point for Kid Icarus: Uprising Recompiled (`GameActivity`).

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    // Re-reference `zakuro::android_bridge` so the linker keeps all JNI symbols in `.dynsym`.
    let _ = zakuro::android_bridge::data_dir();
    let (_, driver_tmp) = zakuro::android_bridge::driver_dirs();
    if driver_tmp.is_none() {
        if let Some(internal) = app.internal_data_path() {
            zakuro::android_bridge::set_driver_dirs(None, Some(internal.join("drivers")));
        }
    }
    zakuro::run_android(app);
}
