#!/usr/bin/env bash
# Package native Linux x86-64 binaries with the two workers beside the app.
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  echo 'Usage: scripts/package-linux.sh [--version <version>] [--skip-build]' >&2
  exit 2
}

version=$(awk '/^\[workspace.package\]$/ {workspace=1} workspace && /^version = / {gsub(/"/, "", $3); print $3; exit}' Cargo.toml)
skip_build=false
while (($#)); do
  case "$1" in
    --version) (($# >= 2)) || usage; version=$2; shift 2 ;;
    --skip-build) skip_build=true; shift ;;
    *) usage ;;
  esac
done
[[ $version =~ ^[a-zA-Z0-9][a-zA-Z0-9.+_-]*$ ]] || usage
if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
  echo 'Packaging requires a Linux x86-64 host.' >&2
  exit 1
fi

if ! "$skip_build"; then
  if [[ -z ${SHERPA_ONNX_LIB_DIR:-} ]]; then
    sdk=$(bash scripts/fetch-sherpa-libs.sh)
    export SHERPA_ONNX_LIB_DIR=${sdk#SHERPA_ONNX_LIB_DIR=}
  fi
  cargo build --locked --release \
    -p notetaker-app -p notetaker-cli -p notetaker-asr-worker -p notetaker-embed-worker
fi

binaries="${CARGO_TARGET_DIR:-target}/release"
out="$PWD/dist"
name="notetaker-$version-linux-x64"
mkdir -p "$out"
staging=$(mktemp -d "${TMPDIR:-/tmp}/notetaker-package.XXXXXX")
trap 'rm -rf "$staging"' EXIT
package="$staging/$name"
mkdir "$package"
for binary in notetaker-app notetaker notetaker-asr notetaker-embed; do
  install -m755 "$binaries/$binary" "$package/"
done
install -m644 README.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.md \
  packaging/linux/notetaker.desktop crates/app/assets/notetaker-256.png "$package/"

cat > "$package/install-user.sh" <<'INSTALL'
#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
bin="$HOME/.local/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/256x256/apps"
install -m755 notetaker-app notetaker notetaker-asr notetaker-embed "$bin/"
install -m644 notetaker-256.png "$data/icons/hicolor/256x256/apps/notetaker.png"
# Desktop sessions may not include ~/.local/bin in PATH.
while IFS= read -r line; do
  if [[ $line == Exec=* ]]; then
    printf 'Exec="%s/notetaker-app"\n' "$bin"
  else
    printf '%s\n' "$line"
  fi
done < notetaker.desktop > "$data/applications/notetaker.desktop"
printf 'Установлено в %s\n' "$bin"
INSTALL
chmod 755 "$package/install-user.sh"

tarball="$out/$name.tar.gz"
tar -czf "$tarball" -C "$staging" "$name"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
if [[ -n ${GITHUB_OUTPUT:-} ]]; then
  printf 'tarball=%s\nchecksum=%s\n' "$tarball" "$tarball.sha256" >> "$GITHUB_OUTPUT"
fi
printf '%s\n' "$tarball" "$tarball.sha256"
