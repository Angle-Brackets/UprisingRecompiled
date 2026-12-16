#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
RUST_DIR="$ROOT_DIR/platforms/android/rust"
GRADLE_DIR="$ROOT_DIR/platforms/android/app"
JNILIBS_MAIN="$GRADLE_DIR/app/src/main/jniLibs"
JNILIBS_DEBUG="$GRADLE_DIR/app/src/debug/jniLibs"
OUT_DIR="$ROOT_DIR/build/android"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$ANDROID_HOME}"
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
    if [[ -d "$ANDROID_HOME/ndk/27.3.13750724" ]]; then
        export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.3.13750724"
    else
        export ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME/ndk"/* 2>/dev/null | sort -V | tail -n 1)"
    fi
fi
export PATH="$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/platform-tools:$ANDROID_HOME/build-tools/35.0.1:$PATH"

MODE="${1:-all}"      # debug | release | all
ABI_FILTER="${2:-all}" # arm64-v8a | x86_64 | all

case "$ABI_FILTER" in
    all) ABIS=("arm64-v8a" "x86_64") ;;
    arm64-v8a|x86_64) ABIS=("$ABI_FILTER") ;;
    *)
        echo "Usage: $0 [debug|release|all] [arm64-v8a|x86_64|all]" >&2
        exit 2
        ;;
esac

resolve_gradle() {
    if command -v gradle >/dev/null 2>&1; then
        command -v gradle
        return
    fi
    local cached
    cached="$(find "$HOME/.gradle/wrapper/dists" -maxdepth 5 -type f -name gradle -path '*/bin/gradle' 2>/dev/null | sort -V | tail -n 1 || true)"
    if [[ -n "$cached" && -x "$cached" ]]; then
        echo "$cached"
        return
    fi
    echo "error: gradle binary not found on PATH or in ~/.gradle/wrapper/dists" >&2
    exit 1
}

abi_triple() {
    case "$1" in
        arm64-v8a) echo "aarch64-linux-android" ;;
        x86_64) echo "x86_64-linux-android" ;;
    esac
}

stage_runtime_libs() {
    local mode="$1"
    local prebuilt="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64"
    local strip_bin="$prebuilt/bin/llvm-strip"
    local vvl_root
    vvl_root="$(ls -d "$ANDROID_HOME/vulkan-validation-layers"/android-binaries-* 2>/dev/null | sort -V | tail -n 1 || true)"

    for abi in "${ABIS[@]}"; do
        local triple
        triple="$(abi_triple "$abi")"
        mkdir -p "$JNILIBS_MAIN/$abi" "$JNILIBS_DEBUG/$abi"

        # Prune unused dependency cdylibs (e.g. libiroh.so / libiroh_relay.so) that
        # cargo-ndk copies into jniLibs even though libuprising_android.so links them
        # statically via .rlib.
        find "$JNILIBS_MAIN/$abi" -maxdepth 1 -type f -name '*.so' ! -name 'libuprising_android.so' -delete

        local cxx_src="$prebuilt/sysroot/usr/lib/$triple/libc++_shared.so"
        if [[ ! -f "$cxx_src" ]]; then
            echo "error: missing NDK libc++_shared.so at $cxx_src" >&2
            exit 1
        fi
        cp -f "$cxx_src" "$JNILIBS_MAIN/$abi/libc++_shared.so"

        if [[ "$mode" == "release" && -x "$strip_bin" ]]; then
            "$strip_bin" --strip-unneeded "$JNILIBS_MAIN/$abi/libuprising_android.so" "$JNILIBS_MAIN/$abi/libc++_shared.so"
        fi

        if [[ -n "$vvl_root" && -f "$vvl_root/$abi/libVkLayer_khronos_validation.so" ]]; then
            cp -f "$vvl_root/$abi/libVkLayer_khronos_validation.so" \
                "$JNILIBS_DEBUG/$abi/libVkLayer_khronos_validation.so"
        fi
        echo "==> Staged jniLibs/$abi ($mode):"
        ls -lh "$JNILIBS_MAIN/$abi"
    done

    local readelf="$prebuilt/bin/llvm-readelf"
    if [[ " ${ABIS[*]} " == *" arm64-v8a "* && -x "$readelf" && -f "$JNILIBS_MAIN/arm64-v8a/libuprising_android.so" ]]; then
        echo "==> Verifying 16 KB ELF LOAD alignment on arm64-v8a/libuprising_android.so"
        "$readelf" -l "$JNILIBS_MAIN/arm64-v8a/libuprising_android.so" | grep -E "Type|LOAD"
        echo "==> Verifying DT_NEEDED on arm64-v8a/libuprising_android.so"
        "$readelf" -d "$JNILIBS_MAIN/arm64-v8a/libuprising_android.so" | grep NEEDED || true
    fi
}

build_rust() {
    local profile_flag=()
    if [[ "$1" == "release" ]]; then
        profile_flag=("--release")
    fi
    local ndk_args=()
    for abi in "${ABIS[@]}"; do
        ndk_args+=("-t" "$abi")
    done
    echo "==> Building Rust JNI libraries ($1: ${ABIS[*]})"
    (
        cd "$RUST_DIR"
        rm -rf "$JNILIBS_MAIN" "$JNILIBS_DEBUG"
        if [[ "$1" == "release" ]]; then
            CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=symbols \
                cargo ndk "${ndk_args[@]}" -P 30 -o "$JNILIBS_MAIN" build "${profile_flag[@]}"
        else
            cargo ndk "${ndk_args[@]}" -P 30 -o "$JNILIBS_MAIN" build "${profile_flag[@]}"
        fi
    )
    stage_runtime_libs "$1"
}

GRADLE_BIN="$(resolve_gradle)"
mkdir -p "$OUT_DIR"

if [[ "$MODE" == "debug" || "$MODE" == "all" ]]; then
    build_rust debug
    echo "==> Assembling Android Debug APK"
    (cd "$GRADLE_DIR" && "$GRADLE_BIN" :app:assembleDebug)
    cp -f "$GRADLE_DIR/app/build/outputs/apk/debug/app-debug.apk" \
        "$OUT_DIR/UprisingRecompiled-android-debug.apk"
fi

if [[ "$MODE" == "release" || "$MODE" == "all" ]]; then
    build_rust release
    echo "==> Assembling Android Release APK"
    (cd "$GRADLE_DIR" && "$GRADLE_BIN" :app:assembleRelease)
    if [[ -f "$GRADLE_DIR/app/build/outputs/apk/release/app-release.apk" ]]; then
        cp -f "$GRADLE_DIR/app/build/outputs/apk/release/app-release.apk" \
            "$OUT_DIR/UprisingRecompiled-android-release.apk"
    elif [[ -f "$GRADLE_DIR/app/build/outputs/apk/release/app-release-unsigned.apk" ]]; then
        cp -f "$GRADLE_DIR/app/build/outputs/apk/release/app-release-unsigned.apk" \
            "$OUT_DIR/UprisingRecompiled-android-release.apk"
    fi
fi

echo "==> Android build outputs ready in $OUT_DIR:"
ls -lh "$OUT_DIR"
