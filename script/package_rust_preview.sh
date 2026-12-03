#!/usr/bin/env bash
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
# shellcheck source=script/rust_macos_bundle.sh
source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
export SDKROOT="${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-15.0}"
IDENTITY="${FREELY_SIGN_IDENTITY:--}"

cargo build --locked --release -p freely-mac-host -p freely-desktop \
  --bin freely_mac_launcher --bin freely_mac_host --bin freely_mac_panel --bin freely_mac_session

BIN_DIR="${CARGO_TARGET_DIR:-target}/release"
APP_BUNDLE="$PROJECT_ROOT/dist/Freely Rust Preview.app"
if [[ -e "$APP_BUNDLE" ]]; then
  current_launcher="$APP_BUNDLE/Contents/MacOS/FreelyRustPreview"
  if [[ ! -x "$current_launcher" || $("$current_launcher" --status) != null ]]; then
    echo "Quit Freely Rust Preview before replacing $APP_BUNDLE." >&2
    exit 1
  fi
fi
mkdir -p "$PROJECT_ROOT/dist"
staging="$(mktemp -d "$PROJECT_ROOT/dist/.rust-preview.XXXXXX")"
staged_app="$staging/Freely Rust Preview.app"
cleanup() {
  if [[ -e "$staging/previous.app" && ! -e "$APP_BUNDLE" ]]; then
    mv "$staging/previous.app" "$APP_BUNDLE" || return 1
  fi
  rm -rf "$staging"
}
trap cleanup EXIT

stage_rust_macos_bundle "$staged_app" "$BIN_DIR" 'Freely Rust Preview' FreelyRustPreview \
  local.freely.rust-preview 0.3.0 1 "$PROJECT_ROOT/Freely/Resources/model-manifest.json"
sign_rust_macos_bundle "$staged_app" --sign "$IDENTITY"

if [[ -e "$APP_BUNDLE" ]]; then
  mv "$APP_BUNDLE" "$staging/previous.app"
fi
mv "$staged_app" "$APP_BUNDLE"
echo "$APP_BUNDLE"
