#!/usr/bin/env bash
set -euo pipefail
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
if [[ "$(uname -s)" == Darwin && "${1:-}" != --help && "${1:-}" != -h ]]; then
  # shellcheck source=script/rust_macos_bundle.sh
  source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
  configure_rust_macos_build
fi
exec cargo test --workspace --locked \
  --features freely-mac-host/desktop-release,freely-desktop/whisper-local "$@"
