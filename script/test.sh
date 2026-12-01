#!/usr/bin/env bash
set -euo pipefail
TASK_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$TASK_ROOT"
if [[ "${1:-}" != --legacy-swift ]]; then
  if [[ "$(uname -s)" == Darwin && "${1:-}" != --help && "${1:-}" != -h ]]; then
    PROJECT_ROOT="$TASK_ROOT"
    # shellcheck source=script/rust_macos_bundle.sh
    source "$PROJECT_ROOT/script/rust_macos_bundle.sh"
    configure_rust_macos_build
  fi
  exec cargo test --workspace --locked \
    --features freely-mac-host/desktop-release,freely-desktop/whisper-local "$@"
fi
shift

if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app/Contents/Developer ]]; then
  export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi
if [[ $# -eq 0 ]]; then
  exec "$TASK_ROOT/script/harness.py" run
fi
swift test --package-path Packages/FreelyCore
swift test --arch arm64 --no-parallel "$@"
