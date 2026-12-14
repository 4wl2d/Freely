#!/usr/bin/env bash
set -euo pipefail
TASK_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
case "${1:-}" in
  --ci-unsigned|--notarize|--help|-h) exec "$TASK_ROOT/script/package_rust_macos.sh" "$@" ;;
  *) exec "$TASK_ROOT/script/package_rust_macos.sh" --ci-unsigned "$@" ;;
esac
