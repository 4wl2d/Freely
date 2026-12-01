#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: package_rust_macos.sh {--ci-unsigned|--notarize} [--bin-dir DIR] [--output-dir DIR]

  --ci-unsigned  Create and verify an ad hoc signed CI disk image.
  --notarize     Create a Developer ID signed and notarized disk image. Requires
                 FREELY_SIGN_IDENTITY and an existing FREELY_NOTARY_PROFILE.
  --bin-dir      Stage prebuilt binaries from DIR in CI mode.
  --output-dir   Write the verified disk image, SHA-256 and file inventory to DIR.

Without --bin-dir, builds the four binaries for native macOS ARM64.
EOF
}

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

mode="${1:-}"
case "$mode" in
  --ci-unsigned|--notarize) shift ;;
  --help|-h) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac

bin_dir=""
output_dir=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir|--output-dir)
      [[ $# -ge 2 && -n "$2" ]] || die "$1 requires a directory."
      directory="$2"
      [[ "$directory" == /* ]] || directory="$PWD/$directory"
      if [[ "$1" == --bin-dir ]]; then
        bin_dir="$directory"
      else
        output_dir="$directory"
      fi
      shift 2
      ;;
    *) die "Unknown argument: $1" ;;
  esac
done

[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || die 'Run packaging on macOS ARM64.'
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
# shellcheck source=script/rust_macos_bundle.sh
source "$PROJECT_ROOT/script/rust_macos_bundle.sh"

export MACOSX_DEPLOYMENT_TARGET=15.0
version=1.0.0
build_number=3
identifier=local.freely.app
rust_target=aarch64-apple-darwin
dmg_name="Freely-$version-macos-arm64.dmg"
inventory_name="$dmg_name.contents.sha256"
notary_name="$dmg_name.notary.json"

if [[ "$mode" == --notarize ]]; then
  [[ -z "$bin_dir" ]] || die '--notarize builds the release binaries from this checkout.'
  : "${FREELY_SIGN_IDENTITY:?Set a Developer ID Application signing identity.}"
  : "${FREELY_NOTARY_PROFILE:?Set an existing notarytool keychain profile.}"
  [[ "$FREELY_SIGN_IDENTITY" != - ]] || die 'Notarization requires Developer ID Application signing.'
  signing=(--sign "$FREELY_SIGN_IDENTITY" --timestamp)
  notarization=(--keychain-profile "$FREELY_NOTARY_PROFILE")
  if [[ -n "${FREELY_SIGN_KEYCHAIN:-}" ]]; then
    signing+=(--keychain "$FREELY_SIGN_KEYCHAIN")
  fi
  if [[ -n "${FREELY_NOTARY_KEYCHAIN:-}" ]]; then
    notarization+=(--keychain "$FREELY_NOTARY_KEYCHAIN")
  fi
  output_dir="${output_dir:-$PROJECT_ROOT/dist/rust-macos-release}"
else
  signing=(--sign - --timestamp=none)
  output_dir="${output_dir:-$PROJECT_ROOT/dist/rust-macos-ci}"
fi

verify_output_is_clear() {
  local name
  for name in "$dmg_name" "$dmg_name.sha256" "$inventory_name" "$notary_name"; do
    [[ ! -e "$output_dir/$name" && ! -L "$output_dir/$name" ]] || die "Artifact already exists: $output_dir/$name"
  done
}
verify_output_is_clear

if [[ -z "$bin_dir" ]]; then
  export SDKROOT="${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}"
  configure_rust_macos_whisper
  cargo build --locked --release --target "$rust_target" \
    --features freely-mac-host/desktop-release,freely-desktop/whisper-local \
    -p freely-mac-host -p freely-desktop \
    --bin freely_mac_launcher --bin freely_mac_host --bin freely_mac_panel --bin freely_mac_session
  bin_dir="${CARGO_TARGET_DIR:-target}/$rust_target/release"
fi

for binary in freely_mac_launcher freely_mac_host freely_mac_panel freely_mac_session; do
  path="$bin_dir/$binary"
  [[ -f "$path" ]] || die "Missing binary: $path"
  [[ "$(xcrun lipo -archs "$path")" == arm64 ]] || die "Expected a native ARM64 binary: $path"
  xcrun vtool -show-build "$path" | awk '$1 == "platform" && $2 == "MACOS" { platform = 1 }
    $1 == "minos" && $2 == "15.0" { minos = 1 }
    END { exit !(platform && minos) }' || die "Expected a macOS 15.0 deployment target: $path"
done

mkdir -p "$output_dir"
staging="$(mktemp -d "$output_dir/.freely-macos.XXXXXX")"
mount="$staging/mounted"
mounted=false
publish_lock="$output_dir/.freely-macos-publish"
publishing=false
moving_artifacts=false
cleanup() {
  if "$publishing"; then
    # The DMG is moved last. Remove this run's sidecars if publication failed first.
    if "$moving_artifacts" && [[ -e "$staging/$dmg_name" ]]; then
      rm -f "$output_dir/$notary_name" "$output_dir/$inventory_name" "$output_dir/$dmg_name.sha256"
    fi
    rmdir "$publish_lock"
  fi
  if "$mounted" && ! hdiutil detach "$mount" >/dev/null; then
    printf 'Could not detach the staged disk image at %s\n' "$mount" >&2
    return 1
  fi
  rm -rf "$staging"
}
trap cleanup EXIT

disk_root="$staging/disk"
app="$disk_root/Freely.app"
dmg="$staging/$dmg_name"
model_manifest="$PROJECT_ROOT/Resources/Models/macos-parakeet-v3.json"
mkdir -p "$disk_root" "$mount"
stage_rust_macos_bundle "$app" "$bin_dir" Freely Freely "$identifier" "$version" "$build_number" "$model_manifest"
for license in LICENSE NOTICE THIRD_PARTY_NOTICES.md; do
  install -m 644 "$PROJECT_ROOT/$license" "$app/Contents/Resources/Licenses/$license"
done
sign_rust_macos_bundle "$app" "${signing[@]}"

ln -s /Applications "$disk_root/Applications"
hdiutil create -srcfolder "$disk_root" -fs HFS+ -volname Freely -format UDZO "$dmg"
if [[ "$mode" == --notarize ]]; then
  app_signature="$(codesign --display --verbose=4 "$app" 2>&1)"
  [[ "$app_signature" == *'Authority=Developer ID Application:'* ]] || die 'Expected a Developer ID Application signature.'
  codesign --force --identifier "$identifier.dmg" "${signing[@]}" "$dmg"
  codesign --verify --strict "$dmg"
  # The single outer submission covers the app and its nested code.
  if ! xcrun notarytool submit "$dmg" "${notarization[@]}" --wait --output-format json > "$staging/$notary_name" ||
      [[ "$(plutil -extract status raw -o - "$staging/$notary_name")" != Accepted ]]; then
    cat "$staging/$notary_name" >&2
    die 'Apple notarization did not accept this image.'
  fi
  xcrun stapler staple "$dmg"
  xcrun stapler validate "$dmg"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
else
  printf 'Ad hoc signed CI artifact.\n'
fi

hdiutil verify "$dmg"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$dmg"
mounted=true
[[ "$(readlink "$mount/Applications")" == /Applications ]]
mounted_app="$mount/Freely.app"
codesign --verify --deep --strict "$mounted_app"
cmp "$model_manifest" "$mounted_app/Contents/Resources/model-manifest.json"
if [[ "$mode" == --notarize ]]; then
  spctl --assess --type execute --verbose=2 "$mounted_app"
fi
(
  cd "$mounted_app"
  find Contents -type f -exec shasum -a 256 {} + | LC_ALL=C sort -k 2
) > "$staging/$inventory_name"
hdiutil detach "$mount"
mounted=false

(
  cd "$staging"
  shasum -a 256 "$dmg_name" > "$dmg_name.sha256"
)
mkdir "$publish_lock" || die "Another package run owns $output_dir."
publishing=true
verify_output_is_clear
moving_artifacts=true
if [[ "$mode" == --notarize ]]; then
  mv "$staging/$notary_name" "$output_dir/"
fi
mv "$staging/$inventory_name" "$staging/$dmg_name.sha256" "$dmg" "$output_dir/"
printf '%s\n' "$output_dir/$dmg_name"
