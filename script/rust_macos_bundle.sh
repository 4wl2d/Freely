#!/usr/bin/env bash

# Sourced by the macOS Rust build and packaging entry points.

readonly freely_macos_product_version=1.0.0
readonly freely_macos_product_build=3
readonly freely_macos_product_identifier=local.freely.app
readonly freely_macos_target=aarch64-apple-darwin
readonly freely_macos_model_manifest="$PROJECT_ROOT/Resources/Models/macos-parakeet-v3.json"

configure_rust_macos_whisper() {
  local clang
  clang="$(xcrun --find clang)" || return 1
  LIBCLANG_PATH="$(cd "$(dirname "$clang")/../lib" && pwd)" || return 1
  if [[ ! -f "$LIBCLANG_PATH/libclang.dylib" ]] || ! command -v cmake >/dev/null; then
    printf '%s\n' 'Whisper requires the Xcode libclang library and CMake.' >&2
    return 1
  fi
  unset WHISPER_DONT_GENERATE_BINDINGS
  export LIBCLANG_PATH GGML_NATIVE=OFF
}

configure_rust_macos_build() {
  if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app/Contents/Developer ]]; then
    export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
  fi
  export MACOSX_DEPLOYMENT_TARGET=15.0
  SDKROOT="${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}"
  export SDKROOT
  configure_rust_macos_whisper
}

build_rust_macos_product() {
  local profile="$1"
  configure_rust_macos_build
  cargo build --locked --profile "$profile" --target "$freely_macos_target" \
    --features freely-mac-host/desktop-release,freely-desktop/whisper-local \
    -p freely-mac-host -p freely-desktop \
    --bin freely_mac_launcher --bin freely_mac_host --bin freely_mac_panel --bin freely_mac_session
}

make_rust_macos_bundle() {
  local bundle="$1" executable="$2" display_name="$3" identifier="$4" binary="$5"
  local version="$6" build_number="$7"
  mkdir -p "$bundle/Contents/MacOS"
  install -m 755 "$binary" "$bundle/Contents/MacOS/$executable"
  cat > "$bundle/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$display_name</string>
  <key>CFBundleDisplayName</key><string>$display_name</string>
  <key>CFBundleExecutable</key><string>$executable</string>
  <key>CFBundleIdentifier</key><string>$identifier</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$build_number</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
}

add_rust_macos_audio_usage() {
  local plist="$1" identifier="$2"
  if [[ "$identifier" == local.freely.app ]]; then
    plutil -insert NSMicrophoneUsageDescription -string \
      'Transcribe the microphone you choose during a session you start. Cloud transcription requires your consent.' "$plist"
    plutil -insert NSAudioCaptureUsageDescription -string \
      'Transcribe the meeting audio you choose. Cloud transcription requires your consent.' "$plist"
    plutil -insert NSScreenCaptureUsageDescription -string \
      'Capture the screen source you choose for a question or presentation.' "$plist"
  else
    plutil -insert NSMicrophoneUsageDescription -string \
      'Transcribe the selected microphone locally during a Freely session.' "$plist"
    plutil -insert NSAudioCaptureUsageDescription -string \
      'Transcribe selected meeting application audio locally.' "$plist"
  fi
}

stage_rust_macos_bundle() {
  local app="$1" bin_dir="$2" display_name="$3" launcher="$4" identifier="$5"
  local version="$6" build_number="$7" model_manifest="$8"
  local helpers="$app/Contents/Helpers" resources="$app/Contents/Resources"

  make_rust_macos_bundle "$app" "$launcher" "$display_name" "$identifier" \
    "$bin_dir/freely_mac_launcher" "$version" "$build_number"
  make_rust_macos_bundle "$helpers/FreelyHost.app" FreelyHost 'Freely Host' "$identifier.host" \
    "$bin_dir/freely_mac_host" "$version" "$build_number"
  plutil -remove LSUIElement "$helpers/FreelyHost.app/Contents/Info.plist"
  plutil -insert LSBackgroundOnly -bool true "$helpers/FreelyHost.app/Contents/Info.plist"
  make_rust_macos_bundle "$helpers/FreelyPanel.app" FreelyPanel 'Freely Panel' "$identifier.panel" \
    "$bin_dir/freely_mac_panel" "$version" "$build_number"
  make_rust_macos_bundle "$helpers/FreelySession.app" FreelySession 'Freely Session' "$identifier.session" \
    "$bin_dir/freely_mac_session" "$version" "$build_number"

  mkdir -p "$resources"
  install -m 644 "$model_manifest" "$resources/model-manifest.json"
  install -m 644 "$PROJECT_ROOT/Resources/AppIcon.icns" "$resources/AppIcon.icns"
  ditto "$PROJECT_ROOT/Resources/Licenses" "$resources/Licenses"
  plutil -insert CFBundleIconFile -string AppIcon "$app/Contents/Info.plist"
  add_rust_macos_audio_usage "$app/Contents/Info.plist" "$identifier"
  add_rust_macos_audio_usage "$helpers/FreelySession.app/Contents/Info.plist" "$identifier"
  if [[ -n "${FREELY_OAUTH_CLIENT_ID:-}" ]]; then
    plutil -insert FreelyOAuthClientID -string "$FREELY_OAUTH_CLIENT_ID" "$app/Contents/Info.plist"
  fi
  plutil -lint "$app/Contents/Info.plist" "$helpers/FreelyHost.app/Contents/Info.plist" \
    "$helpers/FreelyPanel.app/Contents/Info.plist" "$helpers/FreelySession.app/Contents/Info.plist"
}

stage_rust_macos_product() {
  local app="$1" bin_dir="$2" license
  stage_rust_macos_bundle "$app" "$bin_dir" Freely Freely "$freely_macos_product_identifier" \
    "$freely_macos_product_version" "$freely_macos_product_build" "$freely_macos_model_manifest"
  for license in LICENSE NOTICE THIRD_PARTY_NOTICES.md; do
    install -m 644 "$PROJECT_ROOT/$license" "$app/Contents/Resources/Licenses/$license"
  done
}

sign_rust_macos_bundle() {
  local app="$1" helpers="$1/Contents/Helpers"
  shift
  codesign --force --options runtime "$@" "$helpers/FreelyHost.app"
  codesign --force --options runtime "$@" "$helpers/FreelyPanel.app"
  codesign --force --options runtime "$@" --entitlements "$PROJECT_ROOT/Resources/Freely.entitlements" \
    "$helpers/FreelySession.app"
  codesign --force --options runtime "$@" "$app"
  codesign --verify --deep --strict "$app"
}
