#!/usr/bin/env bash
# Build a self-contained Apple Silicon app and drag-to-Applications disk image.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ "$(uname -s)" != Darwin ]; then
  echo 'Packaging requires macOS (codesign, plutil, hdiutil).' >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET=14.4
target=aarch64-apple-darwin
skip_build=false
case "${1:-}" in
  '') ;;
  --skip-build) skip_build=true ;;
  *) echo 'Usage: scripts/package-macos.sh [--skip-build]' >&2; exit 2 ;;
esac
lib_dir=$(cd "${SHERPA_ONNX_LIB_DIR:?Run scripts/fetch-sherpa-libs.sh and set SHERPA_ONNX_LIB_DIR}" && pwd -P)
export SHERPA_ONNX_LIB_DIR="$lib_dir"
if [ "$skip_build" = false ]; then
  cargo build --locked --release --target "$target" \
    -p notetaker-cli -p notetaker-asr-worker -p notetaker-embed-worker
  npm --prefix ui ci
  npm --prefix ui run build
  cargo build --manifest-path crates/desktop-tauri/Cargo.toml --release \
    --features custom-protocol --target "$target"
fi
version=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "notetaker-app"))')
metadata_target=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
binaries="$metadata_target/$target/release"
gui_binary="${GUI_BINARY:-$PWD/crates/desktop-tauri/target/$target/release/notetaker-desktop}"
out="$PWD/dist"
mkdir -p "$out"
staging=$(mktemp -d "${TMPDIR:-/tmp}/notetaker-package.XXXXXX")
trap 'rm -rf "$staging"' EXIT
app="$staging/notetaker.app"
frameworks="$app/Contents/Frameworks"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$frameworks"

audit_dependencies() {
  local file=$1 allowed=$2 dependencies
  dependencies=$(otool -L "$file")
  if tail -n +2 <<< "$dependencies" | awk '{print $1}' | grep -Ev "$allowed" > "$staging/dependencies"; then
    echo "Unexpected dependencies in $file:" >&2
    cat "$staging/dependencies" >&2
    exit 1
  fi
}

system='^(/System/Library/|/usr/lib/)'
ort='^@rpath/libonnxruntime\.dylib$'
sherpa='^@rpath/libsherpa-onnx-c-api\.dylib$'
# The pinned SDK already uses these install names and @loader_path for dylibs.
for library in libonnxruntime.dylib libsherpa-onnx-c-api.dylib; do
  cp "$lib_dir/$library" "$frameworks/$library"
  lipo "$frameworks/$library" -verify_arch arm64
  audit_dependencies "$frameworks/$library" "$system|$ort|$sherpa"
  codesign --force --sign - "$frameworks/$library"
done
for binary in notetaker-app notetaker-asr notetaker-embed notetaker; do
  source_bin="$binaries/$binary"
  if [ "$binary" = notetaker-app ]; then
    source_bin="$gui_binary"
  fi
  test -x "$source_bin"
  lipo "$source_bin" -verify_arch arm64
  file="$app/Contents/MacOS/$binary"
  cp "$source_bin" "$file"
  allowed="$system"
  case "$binary" in
    notetaker-asr) allowed="$system|$ort|$sherpa" ;;
    notetaker-embed) allowed="$system|$ort" ;;
  esac
  if [ "$binary" = notetaker-asr ] || [ "$binary" = notetaker-embed ]; then
    install_name_tool -rpath "$lib_dir" @loader_path/../Frameworks "$file"
  fi
  audit_dependencies "$file" "$allowed"
  codesign --force --sign - "$file"
done
python3 scripts/generate-icons.py --icns "$app/Contents/Resources/notetaker.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.notetaker.app</string>
<key>CFBundleName</key><string>notetaker</string>
<key>CFBundleDisplayName</key><string>notetaker</string>
<key>CFBundleExecutable</key><string>notetaker-app</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleIconFile</key><string>notetaker.icns</string>
<key>LSMinimumSystemVersion</key><string>14.4</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSMicrophoneUsageDescription</key><string>notetaker записывает ваш микрофон для локальной расшифровки встреч.</string>
<key>NSDocumentsFolderUsageDescription</key><string>notetaker хранит встречи в папке «Документы/notetaker».</string>
<key>NSAudioCaptureUsageDescription</key><string>notetaker записывает звук собеседников для локальной расшифровки встреч.</string>
</dict></plist>
PLIST
cat > "$staging/audio.entitlements" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>com.apple.security.device.audio-input</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Contents/Info.plist" "$staging/audio.entitlements"
codesign --force --deep --sign - --entitlements "$staging/audio.entitlements" "$app"
codesign --verify --deep --strict --verbose=2 "$app"
test "$("$app/Contents/MacOS/notetaker-asr" check-provider cpu)" = cpu
test "$("$app/Contents/MacOS/notetaker-asr" check-provider coreml)" = coreml
"$app/Contents/MacOS/notetaker-embed" --help
for binary in notetaker-app notetaker-asr notetaker-embed notetaker; do
  test -x "$app/Contents/MacOS/$binary"
done
test -s "$app/Contents/Resources/notetaker.icns"
# dmgbuild lays out the window through .DS_Store, without scripting Finder.
python3 -m venv "$staging/venv"
"$staging/venv/bin/pip" install --quiet --disable-pip-version-check \
  dmgbuild==1.6.7 ds_store==1.3.3 mac_alias==2.2.3
tiffutil -cathidpicheck packaging/macos/dmg-background.png packaging/macos/dmg-background@2x.png \
  -out "$staging/background.tiff"
dmg="$out/notetaker-$version-macos-arm64.dmg"
# hdiutil intermittently fails with "Resource busy" on CI runners; retry it.
for attempt in 1 2 3 4 5; do
  rm -f "$dmg"
  if "$staging/venv/bin/dmgbuild" -s scripts/dmg-settings.py -D app="$app" \
    -D background="$staging/background.tiff" "notetaker $version" "$dmg"; then
    break
  fi
  if [ "$attempt" = 5 ]; then
    echo 'dmgbuild failed after 5 attempts' >&2
    exit 1
  fi
  sleep 10
done
(cd "$out" && shasum -a 256 "$(basename "$dmg")" > "$(basename "$dmg").sha256")
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  echo "dmg=$dmg" >> "$GITHUB_OUTPUT"
  echo "checksum=$dmg.sha256" >> "$GITHUB_OUTPUT"
fi
printf '%s\n' "$dmg" "$dmg.sha256"
