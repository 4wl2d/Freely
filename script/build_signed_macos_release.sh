#!/usr/bin/env bash
set -euo pipefail

usage() {
  printf '%s\n' 'Usage: build_signed_macos_release.sh --revision SHA --tree SHA (--preflight | --output-dir NEW_ABSOLUTE_DIRECTORY)'
}

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

revision=
tree=
output_dir=
preflight=false
while [[ $# -gt 0 ]]; do
  case "$1" in
    --revision|--tree|--output-dir)
      [[ $# -ge 2 && -n "$2" ]] || die "$1 requires a value."
      case "$1" in
        --revision) revision="$2" ;;
        --tree) tree="$2" ;;
        --output-dir) output_dir="$2" ;;
      esac
      shift 2 ;;
    --preflight) preflight=true; shift ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; die "Unknown argument: $1" ;;
  esac
done

[[ "$revision" =~ ^[0-9a-f]{40}$ && "$tree" =~ ^[0-9a-f]{40}$ ]] ||
  die 'Supply the reviewed full Git revision and source tree.'
if [[ "$preflight" == true ]]; then
  [[ -z "$output_dir" ]] || die 'Preflight does not take an output directory.'
else
  [[ "$output_dir" == /* && ! -e "$output_dir" && ! -L "$output_dir" ]] ||
    die 'Supply a new absolute output directory.'
fi

[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] ||
  die 'Use a native Apple Silicon macOS signing host.'
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_root"

check_checkout() {
  local current_revision current_tree changes
  current_revision="$(git rev-parse HEAD)"
  current_tree="$(git rev-parse 'HEAD^{tree}')"
  changes="$(git status --porcelain=v1 --untracked-files=all)"
  [[ "$current_revision" == "$revision" && "$current_tree" == "$tree" && -z "$changes" ]] ||
    die 'The clean checkout must match the reviewed revision and tree.'
}

check_checkout
if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app/Contents/Developer ]]; then
  export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi
signing_identities() {
  if [[ -n "${FREELY_SIGN_KEYCHAIN:-}" ]]; then
    /usr/bin/security find-identity -v -p codesigning "$FREELY_SIGN_KEYCHAIN"
  else
    /usr/bin/security find-identity -v -p codesigning
  fi
}
missing=false
if [[ -z "${FREELY_SIGN_IDENTITY:-}" || "$FREELY_SIGN_IDENTITY" == - ]]; then
  printf '%s\n' 'Configure FREELY_SIGN_IDENTITY with an exact Developer ID Application name or fingerprint.' >&2
  missing=true
elif ! signing_identities | awk -v requested="$FREELY_SIGN_IDENTITY" '
  match($0, /"Developer ID Application: [^"]+"/) {
    name = substr($0, RSTART + 1, RLENGTH - 2)
    if (name == requested || tolower($2) == tolower(requested)) found = 1
  }
  END { exit !found }
'; then
  printf '%s\n' 'The configured Developer ID Application identity is unavailable in the signing keychain.' >&2
  missing=true
fi
if [[ -z "${FREELY_NOTARY_PROFILE:-}" ]]; then
  printf '%s\n' 'Configure FREELY_NOTARY_PROFILE with a notarization keychain profile for this host.' >&2
  missing=true
fi
if ! command -v cmake >/dev/null || ! xcrun --find notarytool >/dev/null 2>&1; then
  printf '%s\n' 'The signing host needs Xcode with notarytool and CMake on PATH.' >&2
  missing=true
fi
[[ "$missing" == false ]] || exit 1

printf 'Reviewed source: %s / %s\n' "$revision" "$tree"
if [[ "$preflight" == true ]]; then
  printf '%s\n' 'Local signing prerequisites are present. Notary authentication is checked when packaging.'
  exit 0
fi

"$project_root/script/package_rust_macos.sh" --notarize --output-dir "$output_dir"
check_checkout
