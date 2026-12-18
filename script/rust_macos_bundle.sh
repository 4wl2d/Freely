#!/usr/bin/env bash

# Sourced by the macOS Rust build and packaging entry points.

readonly freely_macos_product_version=1.2.0
readonly freely_macos_product_build=8
readonly freely_macos_product_identifier=local.freely.app
readonly freely_macos_target=aarch64-apple-darwin
readonly freely_macos_model_manifest="$PROJECT_ROOT/Resources/Models/macos-parakeet-v3.json"

# A developer SDK can supply CMake without adding it to a GUI app's PATH.
# Avoid choosing between multiple versions on the developer's behalf.
freely_macos_sdk_cmake() {
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  [[ -n "$sdk" && -d "$sdk/cmake" ]] || return 1
  local candidates=("$sdk"/cmake/*/bin/cmake)
  [[ ${#candidates[@]} -eq 1 && -f "${candidates[0]}" && -x "${candidates[0]}" ]] || return 1
  printf '%s\n' "${candidates[0]}"
}

freely_macos_cmake() {
  local tool
  if ! tool="$(command -v -- "${CMAKE:-cmake}")"; then
    # An explicit override must either work or fail visibly.
    [[ -z "${CMAKE:-}" ]] || return 1
    tool=/Applications/CMake.app/Contents/bin/cmake
    if [[ ! -x "$tool" ]]; then
      tool="$(freely_macos_sdk_cmake)" || return 1
    fi
  fi
  [[ -f "$tool" && -x "$tool" ]] || return 1
  # Cargo runs dependency build scripts from a different working directory.
  if [[ "$tool" != /* ]]; then tool="$PWD/$tool"; fi
  printf '%s\n' "$tool"
}

configure_rust_macos_whisper() {
  local clang
  clang="$(xcrun --find clang)" || return 1
  LIBCLANG_PATH="$(cd "$(dirname "$clang")/../lib" && pwd)" || return 1
  if [[ ! -f "$LIBCLANG_PATH/libclang.dylib" ]]; then
    printf 'Whisper requires Xcode libclang. Check the selected Xcode installation at %s.\n' "$LIBCLANG_PATH" >&2
    return 1
  fi
  if ! CMAKE="$(freely_macos_cmake)"; then
    printf '%s\n' 'Whisper requires CMake. Set CMAKE to its executable or put cmake on PATH.' >&2
    return 1
  fi
  unset WHISPER_DONT_GENERATE_BINDINGS
  export CMAKE LIBCLANG_PATH GGML_NATIVE=OFF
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

verify_rust_macos_audio_input() {
  local helper entitlement
  for helper in "$1" "$1/Contents/Helpers/FreelySession.app"; do
    entitlement="$(codesign --display --entitlements - --xml "$helper" 2>/dev/null |
      plutil -extract 'com\.apple\.security\.device\.audio-input' raw -o - -)" || entitlement=""
    if [[ "$entitlement" != true ]]; then
      printf 'Missing audio-input entitlement in %s\n' "$helper" >&2
      return 1
    fi
  done
}

sign_rust_macos_bundle() {
  local app="$1" helpers="$1/Contents/Helpers"
  shift
  if [[ "$1" == --sign && "$2" == - &&
        "$(plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist")" == "$freely_macos_product_identifier" ]]; then
    xcrun swift "$PROJECT_ROOT/script/SignPlanHelpers.swift" "$app" "$PROJECT_ROOT/Resources/Freely.entitlements"
  else
    codesign --force --options runtime "$@" "$helpers/FreelyHost.app"
    codesign --force --options runtime "$@" "$helpers/FreelyPanel.app"
    codesign --force --options runtime "$@" --entitlements "$PROJECT_ROOT/Resources/Freely.entitlements" \
      "$helpers/FreelySession.app"
  fi
  # The session requests access, but macOS attributes the microphone prompt
  # to the containing app. Both code signatures need the audio-input grant.
  codesign --force --options runtime "$@" --entitlements "$PROJECT_ROOT/Resources/Freely.entitlements" "$app"
  codesign --verify --deep --strict "$app"
  verify_rust_macos_audio_input "$app"
}

# Caller holds the output lock and stages on the destination volume. A single
# multi-source mv can publish the DMG even after a sidecar fails to move.
publish_rust_macos_artifacts() (
  local staging="$1" output="$2" image="$3" name moved=0
  shift 3
  local artifacts=("$@" "$image")

  # shellcheck disable=SC2329 # Invoked by the subshell's EXIT trap.
  rollback_partial_publication() {
    if (( moved < ${#artifacts[@]} )); then
      while (( moved > 0 )); do
        moved=$((moved - 1))
        mv -n "$output/${artifacts[moved]}" "$staging/"
      done
    fi
  }
  trap 'rollback_partial_publication' EXIT
  for name in "${artifacts[@]}"; do
    mv -n "$staging/$name" "$output/" || return 1
    # BSD mv -n returns success even when it leaves an existing file alone.
    if [[ -e "$staging/$name" ]]; then
      printf 'Artifact already exists: %s\n' "$output/$name" >&2
      return 1
    fi
    moved=$((moved + 1))
  done
)
