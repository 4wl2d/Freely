#!/usr/bin/env bash
set -euo pipefail

# A contributor can keep an existing Preview, including a running one, by
# staging this build in a separate directory. CI uses the conventional path.
output_dir=""
case "${1:-}" in
  -h|--help)
    printf '%s\n' 'Usage: script/package_rust_preview.sh [--output-dir DIR]' \
      'Build the separate macOS Preview for synthetic fixtures. An explicit destination must have no Preview bundle.'
    exit 0
    ;;
  --output-dir)
    [[ $# == 2 && -n "${2:-}" ]] || { echo 'Provide a directory after --output-dir.' >&2; exit 2; }
    output_dir="$2"
    [[ "$output_dir" == /* ]] || output_dir="$PWD/$output_dir"
    ;;
  "") ;;
  *) echo 'Use --help for supported Preview package options.' >&2; exit 2 ;;
esac

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
destination="${output_dir:-$PROJECT_ROOT/dist}"
APP_BUNDLE="$destination/Freely Rust Preview.app"

check_destination() {
  if [[ -L "$APP_BUNDLE" || ( -n "$output_dir" && -e "$APP_BUNDLE" ) ]]; then
    echo "Choose a fresh Preview output directory. $APP_BUNDLE already exists." >&2
    return 1
  fi
  if [[ -e "$APP_BUNDLE" ]]; then
    local current_launcher="$APP_BUNDLE/Contents/MacOS/FreelyRustPreview"
    if [[ ! -x "$current_launcher" || $("$current_launcher" --status) != null ]]; then
      echo "Quit Freely Rust Preview before replacing $APP_BUNDLE." >&2
      return 1
    fi
  fi
}
check_destination
# shellcheck source=script/rust_macos_bundle.sh
source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
export SDKROOT="${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-15.0}"
IDENTITY="${FREELY_SIGN_IDENTITY:--}"

cargo build --locked --release -p freely-mac-host -p freely-desktop \
  --bin freely_mac_launcher --bin freely_mac_host --bin freely_mac_panel --bin freely_mac_session

BIN_DIR="${CARGO_TARGET_DIR:-target}/release"
mkdir -p "$destination"
staging="$(mktemp -d "$destination/.rust-preview.XXXXXX")"
staged_app="$staging/Freely Rust Preview.app"
cleanup() {
  if [[ -e "$staging/previous.app" && ! -e "$APP_BUNDLE" ]]; then
    mv "$staging/previous.app" "$APP_BUNDLE" || return 1
  fi
  rm -rf "$staging"
}
trap cleanup EXIT

stage_rust_macos_bundle "$staged_app" "$BIN_DIR" 'Freely Rust Preview' FreelyRustPreview \
  local.freely.rust-preview 0.3.0 1 "$freely_macos_model_manifest"
sign_rust_macos_bundle "$staged_app" --sign "$IDENTITY"

check_destination
if [[ -e "$APP_BUNDLE" ]]; then
  mv "$APP_BUNDLE" "$staging/previous.app"
fi
mv "$staged_app" "$APP_BUNDLE"
echo "$APP_BUNDLE"
