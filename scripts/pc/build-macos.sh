#!/usr/bin/env bash
# Builds the macOS .app bundle and distributable .dmg for Kid Icarus: Uprising Recompiled.
# Supports Apple Silicon (arm64), Intel (x64), and universal Mach-O binaries, bundles
# libMoltenVK.dylib (>= 1.3.0), signs with Developer ID (or ad-hoc when unconfigured),
# and optionally notarizes + staples the resulting DMG.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: build-macos.sh [--arch arm64|x64|universal]

Options:
  --arch <arch>   Target architecture: arm64 (default), x64, or universal
  -h, --help      Show this help message

Optional environment variables:
  OUT_DIR                 Output directory (default: build/pc)
  MOLTENVK_DYLIB          Explicit path to libMoltenVK.dylib (>= 1.3.0)
  APPLE_SIGN_IDENTITY     Developer ID Application signing identity (ad-hoc if unset)
  APPLE_NOTARY_KEY_PATH   App Store Connect API key (.p8) path for notarization
  APPLE_NOTARY_KEY_ID     App Store Connect API key ID
  APPLE_NOTARY_ISSUER     App Store Connect API issuer UUID
  APPLE_ID                Apple ID email (alternative notarization auth)
  APPLE_TEAM_ID           Apple Developer Team ID (alternative notarization auth)
  APPLE_APP_PASSWORD      App-specific password (alternative notarization auth)
  APPLE_NOTARY_TIMEOUT_SECS Poll timeout in seconds for notarytool (default: 900)
  APPLE_SKIP_NOTARIZE       Set to 1/true to sign without submitting to notarytool
EOF
}

ARCH="arm64"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --arch requires a value (arm64|x64|universal)" >&2
        exit 1
      fi
      ARCH="$2"
      shift 2
      ;;
    --arch=*)
      ARCH="${1#*=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

case "$ARCH" in
  arm64|x64|universal) ;;
  *)
    echo "ERROR: Invalid --arch '$ARCH' (expected arm64, x64, or universal)" >&2
    exit 1
    ;;
esac

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: scripts/pc/build-macos.sh must be run on macOS." >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

VERSION="$(tr -d ' \r\n' < "$ROOT/VERSION")"
if [[ -z "$VERSION" ]]; then
  echo "ERROR: VERSION file at $ROOT/VERSION is empty." >&2
  exit 1
fi

INFO_PLIST_SRC="$ROOT/platforms/pc/macos/Info.plist"
ENTITLEMENTS_PLIST="$ROOT/platforms/pc/macos/entitlements.plist"
ICON_SRC="$ROOT/platforms/nx/c/icon.jpg"

for required_file in "$INFO_PLIST_SRC" "$ENTITLEMENTS_PLIST" "$ICON_SRC"; do
  if [[ ! -f "$required_file" ]]; then
    echo "ERROR: Required file missing: $required_file" >&2
    exit 1
  fi
done

# Locate libMoltenVK.dylib (>= 1.3.0) before compiling so missing dependencies fail fast.
locate_moltenvk() {
  if [[ -n "${MOLTENVK_DYLIB:-}" ]]; then
    if [[ -f "$MOLTENVK_DYLIB" ]]; then
      echo "$MOLTENVK_DYLIB"
      return 0
    fi
    echo "ERROR: MOLTENVK_DYLIB is set to '$MOLTENVK_DYLIB', but the file does not exist." >&2
    return 1
  fi

  local brew_prefix=""
  if command -v brew >/dev/null 2>&1; then
    brew_prefix="$(brew --prefix molten-vk 2>/dev/null || true)"
    if [[ -n "$brew_prefix" && -f "$brew_prefix/lib/libMoltenVK.dylib" ]]; then
      echo "$brew_prefix/lib/libMoltenVK.dylib"
      return 0
    fi
  fi

  if [[ -f "/opt/homebrew/lib/libMoltenVK.dylib" ]]; then
    echo "/opt/homebrew/lib/libMoltenVK.dylib"
    return 0
  fi

  if [[ -f "/usr/local/lib/libMoltenVK.dylib" ]]; then
    echo "/usr/local/lib/libMoltenVK.dylib"
    return 0
  fi

  cat >&2 <<'EOF'
ERROR: libMoltenVK.dylib (>= 1.3.0) was not found.
Checked:
  1. $MOLTENVK_DYLIB
  2. $(brew --prefix molten-vk)/lib/libMoltenVK.dylib
  3. /opt/homebrew/lib/libMoltenVK.dylib
  4. /usr/local/lib/libMoltenVK.dylib

Install MoltenVK via Homebrew (`brew install molten-vk`) or set MOLTENVK_DYLIB=/path/to/libMoltenVK.dylib.
EOF
  return 1
}

MVK_DYLIB="$(locate_moltenvk)"
echo "Using MoltenVK: $MVK_DYLIB"

# Locate libusb-1.0.0.dylib so SDL3 compiles with HAVE_LIBUSB (Nintendo Switch 2 USB support)
# and the .app bundle stays self-contained without requiring Homebrew on end-user Macs.
locate_libusb() {
  if [[ -n "${LIBUSB_DYLIB:-}" ]]; then
    if [[ -f "$LIBUSB_DYLIB" ]]; then
      echo "$LIBUSB_DYLIB"
      return 0
    fi
    echo "ERROR: LIBUSB_DYLIB is set to '$LIBUSB_DYLIB', but the file does not exist." >&2
    return 1
  fi
  if command -v brew >/dev/null 2>&1; then
    local brew_prefix
    brew_prefix="$(brew --prefix libusb 2>/dev/null || true)"
    if [[ -n "$brew_prefix" && -f "$brew_prefix/lib/libusb-1.0.0.dylib" ]]; then
      echo "$brew_prefix/lib/libusb-1.0.0.dylib"
      return 0
    fi
  fi
  for candidate in \
    "/opt/homebrew/opt/libusb/lib/libusb-1.0.0.dylib" \
    "/opt/homebrew/lib/libusb-1.0.0.dylib" \
    "/usr/local/opt/libusb/lib/libusb-1.0.0.dylib" \
    "/usr/local/lib/libusb-1.0.0.dylib"; do
    if [[ -f "$candidate" ]]; then
      echo "$candidate"
      return 0
    fi
  done
  return 0
}

LIBUSB_DYLIB_PATH="$(locate_libusb)"
if [[ -n "$LIBUSB_DYLIB_PATH" ]]; then
  LIBUSB_PREFIX="$(cd "$(dirname "$LIBUSB_DYLIB_PATH")/.." && pwd)"
  export CMAKE_PREFIX_PATH="${LIBUSB_PREFIX}${CMAKE_PREFIX_PATH:+:$CMAKE_PREFIX_PATH}"
  export PKG_CONFIG_PATH="${LIBUSB_PREFIX}/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
  echo "Using libusb: $LIBUSB_DYLIB_PATH (prefix: $LIBUSB_PREFIX)"
else
  echo "WARNING: libusb-1.0.0.dylib not found (install via 'brew install libusb' for Switch 2 USB support)." >&2
fi

if command -v brew >/dev/null 2>&1; then
  MVK_BREW_VER="$(brew list --versions molten-vk 2>/dev/null || true)"
  if [[ -n "$MVK_BREW_VER" ]]; then
    echo "Homebrew MoltenVK: $MVK_BREW_VER"
    if [[ -z "${MOLTENVK_DYLIB:-}" ]]; then
      python3 - "$MVK_BREW_VER" <<'PY'
import re, sys
line = sys.argv[1]
m = re.search(r"(\d+)\.(\d+)\.(\d+)", line)
if m:
    ver = tuple(int(x) for x in m.groups())
    if ver < (1, 3, 0):
        sys.exit(
            f"ERROR: MoltenVK >= 1.3.0 is required, but Homebrew has {'.'.join(map(str, ver))}. "
            "Run `brew upgrade molten-vk`."
        )
PY
    fi
  fi
fi

OUT_DIR="${OUT_DIR:-$ROOT/build/pc}"
APP_NAME="Kid Icarus Uprising Recompiled.app"
APP_DIR="$OUT_DIR/$APP_NAME"
APP_BIN="$APP_DIR/Contents/MacOS/uprising-recompiled"
DMG_PATH="$OUT_DIR/uprising-recompiled-macos-${ARCH}.dmg"

echo "Building uprising-recompiled v${VERSION} for macOS (${ARCH})..."
case "$ARCH" in
  arm64)
    cargo build --release -p uprising-recompiled --target aarch64-apple-darwin
    ;;
  x64)
    cargo build --release -p uprising-recompiled --target x86_64-apple-darwin
    ;;
  universal)
    cargo build --release -p uprising-recompiled --target aarch64-apple-darwin
    cargo build --release -p uprising-recompiled --target x86_64-apple-darwin
    ;;
esac

SDL_CFG_PATH=""
if [[ -n "${LIBUSB_DYLIB_PATH:-}" ]]; then
  SDL_CFG_PATH="$(find "$ROOT/target" -name SDL_build_config.h 2>/dev/null | head -n 1 || true)"
  if [[ -z "$SDL_CFG_PATH" ]] || ! grep -q "#define HAVE_LIBUSB 1" "$SDL_CFG_PATH"; then
    echo "ERROR: SDL3 built without HAVE_LIBUSB despite libusb at $LIBUSB_DYLIB_PATH (found: ${SDL_CFG_PATH:-none})!" >&2
    [[ -n "$SDL_CFG_PATH" ]] && grep -E "LIBUSB" "$SDL_CFG_PATH" >&2 || true
    exit 1
  fi
  echo "Verified SDL3 libusb config ($SDL_CFG_PATH):"
  grep -E "LIBUSB" "$SDL_CFG_PATH" || true
fi

WORK_TMP="$(mktemp -d)"
trap 'rm -rf "$WORK_TMP"' EXIT

mkdir -p "$OUT_DIR"
rm -rf "$APP_DIR"
mkdir -p \
  "$APP_DIR/Contents/MacOS" \
  "$APP_DIR/Contents/Frameworks" \
  "$APP_DIR/Contents/Resources"

case "$ARCH" in
  arm64)
    cp -f "$ROOT/target/aarch64-apple-darwin/release/uprising-recompiled" "$APP_BIN"
    ;;
  x64)
    cp -f "$ROOT/target/x86_64-apple-darwin/release/uprising-recompiled" "$APP_BIN"
    ;;
  universal)
    lipo -create \
      "$ROOT/target/aarch64-apple-darwin/release/uprising-recompiled" \
      "$ROOT/target/x86_64-apple-darwin/release/uprising-recompiled" \
      -output "$APP_BIN"
    ;;
esac

# Strip local symbols BEFORE signing (stripping after signing invalidates the signature).
strip -x "$APP_BIN"
chmod 755 "$APP_BIN"

# Ensure @executable_path/../Frameworks is in the binary's rpath so bundled dylibs
# (libMoltenVK.dylib, libusb-1.0.0.dylib) resolve cleanly on end-user Macs.
install_name_tool -add_rpath "@executable_path/../Frameworks" "$APP_BIN" 2>/dev/null || true

# Bundle libMoltenVK.dylib (dereferencing symlinks and making it writable for codesign).
cp -fL "$MVK_DYLIB" "$APP_DIR/Contents/Frameworks/libMoltenVK.dylib"
chmod 755 "$APP_DIR/Contents/Frameworks/libMoltenVK.dylib"

# Bundle libusb-1.0.0.dylib alongside MoltenVK when present so SDL3's Switch 2 USB driver loads it.
# Create the libusb-1.0.dylib alias too because SDL3's target_get_dynamic_library() on Apple selects
# libusb-1.0.dylib over libusb-1.0.0.dylib when both exist in Homebrew's prefix.
if [[ -n "${LIBUSB_DYLIB_PATH:-}" ]]; then
  cp -fL "$LIBUSB_DYLIB_PATH" "$APP_DIR/Contents/Frameworks/libusb-1.0.0.dylib"
  chmod 755 "$APP_DIR/Contents/Frameworks/libusb-1.0.0.dylib"
  install_name_tool -id "@rpath/libusb-1.0.0.dylib" "$APP_DIR/Contents/Frameworks/libusb-1.0.0.dylib"
  ln -sf libusb-1.0.0.dylib "$APP_DIR/Contents/Frameworks/libusb-1.0.dylib"
  SDL_LIBUSB_NAME="$(grep -h '#define SDL_LIBUSB_DYNAMIC ' "$SDL_CFG_PATH" 2>/dev/null | head -n 1 | sed -E 's/.*"([^"]+)".*/\1/' || true)"
  if [[ -n "$SDL_LIBUSB_NAME" ]]; then
    echo "SDL3 dynamic libusb target: $SDL_LIBUSB_NAME"
    if [[ ! -e "$APP_DIR/Contents/Frameworks/$SDL_LIBUSB_NAME" ]]; then
      echo "ERROR: Bundled Frameworks/ is missing $SDL_LIBUSB_NAME expected by SDL_LIBUSB_DYNAMIC!" >&2
      exit 1
    fi
  fi
fi

# Render Info.plist with the version from VERSION.
sed "s/__VERSION__/${VERSION}/g" "$INFO_PLIST_SRC" > "$APP_DIR/Contents/Info.plist"

# Generate AppIcon.icns from platforms/nx/c/icon.jpg via sips + iconutil.
# Note: macOS iconutil uses icon_32x32@2x.png for 64x64 (icon_64x64.png is not valid).
ICONSET_DIR="$WORK_TMP/AppIcon.iconset"
mkdir -p "$ICONSET_DIR"
sips -s format png -z 16 16     "$ICON_SRC" --out "$ICONSET_DIR/icon_16x16.png" >/dev/null
sips -s format png -z 32 32     "$ICON_SRC" --out "$ICONSET_DIR/icon_16x16@2x.png" >/dev/null
sips -s format png -z 32 32     "$ICON_SRC" --out "$ICONSET_DIR/icon_32x32.png" >/dev/null
sips -s format png -z 64 64     "$ICON_SRC" --out "$ICONSET_DIR/icon_32x32@2x.png" >/dev/null
sips -s format png -z 128 128   "$ICON_SRC" --out "$ICONSET_DIR/icon_128x128.png" >/dev/null
sips -s format png -z 256 256   "$ICON_SRC" --out "$ICONSET_DIR/icon_128x128@2x.png" >/dev/null
sips -s format png -z 256 256   "$ICON_SRC" --out "$ICONSET_DIR/icon_256x256.png" >/dev/null
sips -s format png -z 512 512   "$ICON_SRC" --out "$ICONSET_DIR/icon_256x256@2x.png" >/dev/null
sips -s format png -z 512 512   "$ICON_SRC" --out "$ICONSET_DIR/icon_512x512.png" >/dev/null
sips -s format png -z 1024 1024 "$ICON_SRC" --out "$ICONSET_DIR/icon_512x512@2x.png" >/dev/null
iconutil -c icns "$ICONSET_DIR" -o "$APP_DIR/Contents/Resources/AppIcon.icns"

# Clear Finder/quarantine xattrs that can cause codesign to reject the bundle.
xattr -cr "$APP_DIR" 2>/dev/null || true

# Code-sign nested framework first, then the outer .app bundle.
if [[ -n "${APPLE_SIGN_IDENTITY:-}" ]]; then
  echo "Signing .app bundle with Developer ID identity: $APPLE_SIGN_IDENTITY"
  codesign --force --options runtime --timestamp \
    --sign "$APPLE_SIGN_IDENTITY" \
    "$APP_DIR/Contents/Frameworks/libMoltenVK.dylib"
  if [[ -f "$APP_DIR/Contents/Frameworks/libusb-1.0.0.dylib" ]]; then
    codesign --force --options runtime --timestamp \
      --sign "$APPLE_SIGN_IDENTITY" \
      "$APP_DIR/Contents/Frameworks/libusb-1.0.0.dylib"
  fi
  codesign --force --options runtime --timestamp \
    --entitlements "$ENTITLEMENTS_PLIST" \
    --sign "$APPLE_SIGN_IDENTITY" \
    "$APP_DIR"
  codesign --verify --deep --strict --verbose=2 "$APP_DIR"

  # Optionally notarize the .app via ditto .zip (avoids macOS 15 DMG diskimages hangs)
  # and staple the ticket directly onto the .app before creating the .dmg.
  NOTARY_AUTH_ARGS=()
  if [[ "${APPLE_SKIP_NOTARIZE:-}" == "1" || "${APPLE_SKIP_NOTARIZE:-}" == "true" ]]; then
    echo "APPLE_SKIP_NOTARIZE is set; skipping notarytool submit and stapler."
  elif [[ -n "${APPLE_NOTARY_KEY_PATH:-}" && -n "${APPLE_NOTARY_KEY_ID:-}" && -n "${APPLE_NOTARY_ISSUER:-}" ]]; then
    if [[ ! -f "$APPLE_NOTARY_KEY_PATH" ]]; then
      echo "ERROR: APPLE_NOTARY_KEY_PATH does not exist: $APPLE_NOTARY_KEY_PATH" >&2
      exit 1
    fi
    NOTARY_AUTH_ARGS=(--key "$APPLE_NOTARY_KEY_PATH" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER")
  elif [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
    NOTARY_AUTH_ARGS=(--apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD")
  else
    echo "Notarization credentials not set; skipping notarytool submit and stapler."
  fi

  if [[ ${#NOTARY_AUTH_ARGS[@]} -gt 0 ]]; then
    NOTARY_ZIP="$WORK_TMP/notarize-app.zip"
    echo "Archiving signed .app for Apple notarization..."
    ditto -c -k --keepParent "$APP_DIR" "$NOTARY_ZIP"
    ls -lh "$NOTARY_ZIP"

    NOTARY_TIMEOUT_SECS="${APPLE_NOTARY_TIMEOUT_SECS:-900}"
    echo "Submitting $NOTARY_ZIP to Apple notary service (poll timeout: ${NOTARY_TIMEOUT_SECS}s)..."
    SUBMIT_JSON="$(python3 - "$NOTARY_ZIP" "${NOTARY_AUTH_ARGS[@]}" <<'PY'
import subprocess, sys
zip_path = sys.argv[1]
auth = sys.argv[2:]
proc = subprocess.run(
    ["xcrun", "notarytool", "submit", zip_path, *auth, "--no-wait", "--output-format", "json"],
    capture_output=True,
    text=True,
    timeout=180,
)
if proc.returncode != 0:
    sys.stderr.write(proc.stdout)
    sys.stderr.write(proc.stderr)
    sys.exit(proc.returncode)
sys.stdout.write(proc.stdout)
PY
)"
    echo "notarytool submit response: $SUBMIT_JSON"
    SUB_ID="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["id"])' "$SUBMIT_JSON")"
    echo "Notarization submission ID: $SUB_ID"

    START_TS="$(date +%s)"
    NOTARY_STATUS=""
    while true; do
      ELAPSED=$(( $(date +%s) - START_TS ))
      INFO_JSON="$(xcrun notarytool info "$SUB_ID" "${NOTARY_AUTH_ARGS[@]}" --output-format json)"
      NOTARY_STATUS="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("status","Unknown"))' "$INFO_JSON")"
      echo "[${ELAPSED}s] Notarization status: $NOTARY_STATUS"
      if [[ "$NOTARY_STATUS" == "Accepted" ]]; then
        break
      elif [[ "$NOTARY_STATUS" == "Invalid" || "$NOTARY_STATUS" == "Rejected" ]]; then
        echo "ERROR: Apple notarization failed ($NOTARY_STATUS). Fetching notary log:" >&2
        xcrun notarytool log "$SUB_ID" "${NOTARY_AUTH_ARGS[@]}" >&2 || true
        exit 1
      fi
      if (( ELAPSED >= NOTARY_TIMEOUT_SECS )); then
        echo "ERROR: Apple notarization still '$NOTARY_STATUS' after ${ELAPSED}s (submission ID: $SUB_ID)." >&2
        echo "Check status later with: xcrun notarytool info $SUB_ID ..." >&2
        exit 1
      fi
      sleep 15
    done

    echo "Stapling notarization ticket to $APP_DIR..."
    xcrun stapler staple "$APP_DIR"
    xcrun stapler validate "$APP_DIR"
  fi
else
  echo "APPLE_SIGN_IDENTITY not set; applying ad-hoc signature."
  codesign --force --deep --sign - \
    --entitlements "$ENTITLEMENTS_PLIST" \
    "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
fi

# Package into a compressed UDZO .dmg with an /Applications drag-install symlink.
DMG_STAGE="$WORK_TMP/dmg-staging"
mkdir -p "$DMG_STAGE"
cp -a "$APP_DIR" "$DMG_STAGE/"
if [[ -f "$ROOT/recomplauncher.json" ]]; then
  cp -f "$ROOT/recomplauncher.json" "$DMG_STAGE/recomplauncher.json"
fi
ln -s /Applications "$DMG_STAGE/Applications"

rm -f "$DMG_PATH"
hdiutil create \
  -volname "Kid Icarus Uprising Recompiled" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

if [[ -n "${APPLE_SIGN_IDENTITY:-}" ]]; then
  codesign --force --timestamp --sign "$APPLE_SIGN_IDENTITY" "$DMG_PATH"
fi

# Also package a RecompLauncher-ready .zip containing the signed/notarized .app
# and recomplauncher.json at the archive root (preserving framework symlinks & signatures).
ZIP_PATH="$OUT_DIR/uprising-recompiled-macos-${ARCH}.zip"
ZIP_STAGE="$WORK_TMP/zip-staging"
mkdir -p "$ZIP_STAGE"
cp -a "$APP_DIR" "$ZIP_STAGE/"
if [[ -f "$ROOT/recomplauncher.json" ]]; then
  cp -f "$ROOT/recomplauncher.json" "$ZIP_STAGE/recomplauncher.json"
fi
rm -f "$ZIP_PATH"
ditto -c -k --sequesterRsrc "$ZIP_STAGE" "$ZIP_PATH"

echo "Built macOS bundle: $APP_DIR"
ls -lh "$DMG_PATH" "$ZIP_PATH"
