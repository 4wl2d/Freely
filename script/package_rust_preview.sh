#!/usr/bin/env bash
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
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

make_bundle() {
  local bundle="$1" executable="$2" display_name="$3" identifier="$4" binary="$5"
  mkdir -p "$bundle/Contents/MacOS"
  install -m 755 "$BIN_DIR/$binary" "$bundle/Contents/MacOS/$executable"
  cat > "$bundle/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$display_name</string>
  <key>CFBundleDisplayName</key><string>$display_name</string>
  <key>CFBundleExecutable</key><string>$executable</string>
  <key>CFBundleIdentifier</key><string>$identifier</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.3.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
}

add_audio_usage() {
  plutil -insert NSMicrophoneUsageDescription -string \
    'Transcribe the selected microphone locally during a Freely session.' "$1"
  plutil -insert NSAudioCaptureUsageDescription -string \
    'Transcribe selected meeting application audio locally.' "$1"
}

make_bundle "$staged_app" FreelyRustPreview 'Freely Rust Preview' local.freely.rust-preview freely_mac_launcher
helpers="$staged_app/Contents/Helpers"
make_bundle "$helpers/FreelyHost.app" FreelyHost 'Freely Host' local.freely.rust-preview.host freely_mac_host
plutil -remove LSUIElement "$helpers/FreelyHost.app/Contents/Info.plist"
plutil -insert LSBackgroundOnly -bool true "$helpers/FreelyHost.app/Contents/Info.plist"
make_bundle "$helpers/FreelyPanel.app" FreelyPanel 'Freely Panel' local.freely.rust-preview.panel freely_mac_panel
make_bundle "$helpers/FreelySession.app" FreelySession 'Freely Session' local.freely.rust-preview.session freely_mac_session

resources="$staged_app/Contents/Resources"
mkdir -p "$resources"
cp Resources/AppIcon.icns Freely/Resources/model-manifest.json "$resources/"
ditto Resources/Licenses "$resources/Licenses"
plutil -insert CFBundleIconFile -string AppIcon "$staged_app/Contents/Info.plist"
add_audio_usage "$staged_app/Contents/Info.plist"
add_audio_usage "$helpers/FreelySession.app/Contents/Info.plist"
if [[ -n "${FREELY_OAUTH_CLIENT_ID:-}" ]]; then
  plutil -insert FreelyOAuthClientID -string "$FREELY_OAUTH_CLIENT_ID" "$staged_app/Contents/Info.plist"
fi
plutil -lint "$staged_app/Contents/Info.plist" \
  "$helpers/FreelyHost.app/Contents/Info.plist" \
  "$helpers/FreelyPanel.app/Contents/Info.plist" "$helpers/FreelySession.app/Contents/Info.plist"

codesign --force --sign "$IDENTITY" --options runtime "$helpers/FreelyHost.app"
codesign --force --sign "$IDENTITY" --options runtime "$helpers/FreelyPanel.app"
codesign --force --sign "$IDENTITY" --options runtime --entitlements Resources/Freely.entitlements \
  "$helpers/FreelySession.app"
codesign --force --sign "$IDENTITY" --options runtime "$staged_app"
codesign --verify --deep --strict "$staged_app"

if [[ -e "$APP_BUNDLE" ]]; then
  mv "$APP_BUNDLE" "$staging/previous.app"
fi
mv "$staged_app" "$APP_BUNDLE"
echo "$APP_BUNDLE"
