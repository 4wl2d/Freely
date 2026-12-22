#!/usr/bin/env bash
# Hosted-only fixture. Always try to preserve verified early frames.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${GITHUB_OUTPUT:?}"
work="$(mktemp -d "$RUNNER_TEMP/freely-preview-surfaces.XXXXXX")"
evidence="$(mktemp -d "$RUNNER_TEMP/freely-macos-synthetic-surfaces.XXXXXX")"
mkdir -m 700 "$work/models"
printf 'evidence_dir=%s\n' "$evidence" >> "$GITHUB_OUTPUT"
# The synthetic suite owns a separate Preview bundle and a per-run profile.
FREELY_SIGN_IDENTITY=- bash script/package_rust_preview.sh
app="$PWD/dist/Freely Rust Preview.app"
manifest="$app/Contents/Resources/model-manifest.json"
cmp "$manifest" Benchmarks/STT/tdt-model-manifest.json
model_directory="$(jq -er '.id + "-" + .revision' "$manifest")"
[[ "$model_directory" =~ ^[a-z0-9-]+-[0-9a-f]{40}$ ]] || exit 1
python3 Benchmarks/STT/fetch_verified_model.py --output "$work/models/$model_directory"
report="$work/receipt.json"
status=0
python3 Benchmarks/MacPreview/verify.py "$app" --suite fixture-snapshots \
  --hosted-timed-window --fixture-model-cache "$work/models" --output "$report" || status=$?
archive_status=0
if [[ -f "$report" && ! -L "$report" ]]; then
  python3 script/ci/archive_macos_surfaces.py "$report" "$evidence" "$status" || archive_status=$?
else
  echo "No fixture receipt was produced."
  archive_status=1
fi
if ((status != 0)); then exit "$status"; fi
exit "$archive_status"
