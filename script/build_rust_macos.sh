#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: script/build_and_run.sh [--release] [--build-only | --verify] [--output-dir DIR]
Build the Rust Desktop app for Apple Silicon macOS and open its new bundle.
Use --build-only to leave the desktop and any running app undisturbed.
Use --verify to wait for the new host and visible panel and print their status.
Add --legacy-swift before the old Swift preview arguments to use that preview.
EOF
}

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

configuration="${FREELY_CONFIGURATION:-debug}"
build_only=false
verify=false
output_dir=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --release) configuration=release ;;
    --build-only) build_only=true ;;
    --verify) verify=true ;;
    --output-dir)
      [[ $# -ge 2 && -n "$2" ]] || die '--output-dir requires a directory.'
      output_dir="$2"
      [[ "$output_dir" == /* ]] || output_dir="$PWD/$output_dir"
      shift
      ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; die "Unknown Rust build option. $1" ;;
  esac
  shift
done
if "$build_only" && "$verify"; then
  die 'Choose either --build-only or --verify.'
fi
case "$configuration" in
  debug) cargo_profile=dev ;;
  release) cargo_profile=release ;;
  *) die 'FREELY_CONFIGURATION must be debug or release.' ;;
esac
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || die 'Run this build on Apple Silicon macOS.'

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
# shellcheck source=script/rust_macos_bundle.sh
source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
build_rust_macos_product "$cargo_profile"

output_dir="${output_dir:-$PROJECT_ROOT/dist/rust-macos-dev}"
mkdir -p "$output_dir"
output_dir="$(cd "$output_dir" && pwd -P)"
build_dir="$(mktemp -d "$output_dir/build.XXXXXX")"
trap 'rm -rf "$build_dir"' EXIT
app="$build_dir/Freely.app"
bin_dir="${CARGO_TARGET_DIR:-target}/$freely_macos_target/$configuration"
stage_rust_macos_product "$app" "$bin_dir"
sign_rust_macos_bundle "$app" --sign - --timestamp=none
trap - EXIT
printf '%s\n' "$app"
if "$build_only"; then
  exit 0
fi

launcher="$app/Contents/MacOS/Freely"
[[ "$("$launcher" --status)" == null ]] || die 'Quit the running Freely before opening the new development build.'
/usr/bin/open -n "$app"
if "$verify"; then
  host="$app/Contents/Helpers/FreelyHost.app/Contents/MacOS/FreelyHost"
  for _ in {1..60}; do
    if status="$("$launcher" --status)" && [[ "$status" != null ]] &&
      [[ "$(plutil -extract visible raw -o - - <<<"$status" 2>/dev/null)" == true ]] &&
      pid="$(plutil -extract host_pid raw -o - - <<<"$status" 2>/dev/null)" &&
      panel="$(plutil -extract panel_pid raw -o - - <<<"$status" 2>/dev/null)" &&
      [[ "$pid" =~ ^[1-9][0-9]*$ && "$panel" =~ ^[1-9][0-9]*$ ]] &&
      /usr/sbin/lsof -nP -a -p "$pid" -d txt -Fn 2>/dev/null | /usr/bin/grep -Fx "n$host" >/dev/null; then
      printf 'Verified Freely host %s and visible panel %s.\n' "$pid" "$panel"
      exit 0
    fi
    sleep 0.2
  done
  die 'The new Freely host did not report a visible panel.'
fi
