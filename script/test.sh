#!/usr/bin/env bash
set -euo pipefail
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"
features=freely-mac-host/desktop-release,freely-desktop/whisper-local
if [[ "${1:-}" == --help || "${1:-}" == -h ]]; then
  printf '%s\n' 'Usage: script/test.sh [--check] [cargo test arguments]' \
    '  --check   Check formatting and run Clippy before the product tests.' ''
  exec cargo test --help
fi
if [[ "$(uname -s)" == Darwin ]]; then
  # shellcheck source=script/rust_macos_bundle.sh
  source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
  configure_rust_macos_build
fi
if [[ "${1:-}" == --check ]]; then
  shift
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked --features "$features" -- -D warnings
fi
exec cargo test --workspace --locked --features "$features" "$@"
