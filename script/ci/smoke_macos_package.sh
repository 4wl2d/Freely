#!/usr/bin/env bash
# Run on a clean CI runner. This launches and quits the mounted product.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${GITHUB_OUTPUT:?}" "${FREELY_CI_RUNNER_ENVIRONMENT:?}"
mount="$(mktemp -d "$RUNNER_TEMP/freely-mounted.XXXXXX")"
hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mount" dist/Freely-1.2.0-macos-arm64.dmg
app="$mount/Freely.app"

cleanup() {
  for ((attempt=0; attempt < 5; attempt++)); do
    if hdiutil detach "$mount"; then return 0; fi
    sleep 1
  done
  echo "Could not detach the Freely disk image" >&2
  return 1
}
trap cleanup EXIT

codesign --verify --deep --strict "$app"
text_size="$RUNNER_TEMP/freely-desktop-text-size"
if python3 script/verify_macos_desktop_text_size.py "$app" "$text_size"; then
  printf 'text_size_evidence=%s\n' "$text_size" >> "$GITHUB_OUTPUT"
else
  diagnostic_status=$?
  if [[ "$diagnostic_status" != 77 ]]; then exit "$diagnostic_status"; fi
  echo "::notice::Desktop text-size evidence requires an existing Screen Recording grant."
fi
python3 script/ci/macos_desktop.py "$app"
