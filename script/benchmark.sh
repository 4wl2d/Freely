#!/usr/bin/env bash
set -euo pipefail
TASK_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$TASK_ROOT"
if [[ -z "${DEVELOPER_DIR:-}" && -d /Applications/Xcode.app/Contents/Developer ]]; then
  export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
fi

usage() {
  cat <<'EOF'
Usage: script/benchmark.sh [--core|--stt-build|--stt-initial|--stt-dual [seconds]|--soak [seconds] [--corpus-dir DIR]]
  --core          Accelerated Rust domain replay (default)
  --soak          Paced macOS Core ML replay with the four-hour memory gate
  --soak seconds  Diagnostic replay with a memory trace
  --corpus-dir    Directory with local.f32 and remote.f32 (default .cache/redesign-soak-corpus)
  --stt-*         Standalone speech comparison harness
EOF
}

new_report() {
  mkdir -p Benchmarks/results/local
  report="$(mktemp -d "$TASK_ROOT/Benchmarks/results/local/$1.XXXXXXXX")/report.json"
  printf 'Benchmark report: %s\n' "$report" >&2
}

case "${1:---core}" in
  --core)
    new_report core
    exec cargo run --locked --release -p freely-core --bin core_replay_4h -- --output "$report"
    ;;
  --stt-build) exec Benchmarks/STT/run.sh build ;;
  --stt-initial) exec Benchmarks/STT/run.sh initial ;;
  --stt-dual) exec Benchmarks/STT/run.sh dual "${2:-1200}" ;;
  --soak)
    if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
      echo 'Use Apple Silicon macOS, or Test-InstalledSpeechSoak.ps1 on Windows.' >&2
      exit 2
    fi
    if [[ "${FREELY_SOAK_UI:-}" == 1 || "${FREELY_SOAK_PRESENTATION:-}" == 1 ||
          "${FREELY_SOAK_NATIVE_CAPTURE:-}" == 1 || -n "${FREELY_SOAK_MODELS:-}" ]]; then
      echo 'This replay uses fixture audio and the verified Desktop model. Swift UI, capture and model overrides are unsupported.' >&2
      exit 2
    fi
    shift
    options=(--release-memory-gate)
    if [[ "${1:-}" =~ ^[1-9][0-9]*$ ]]; then
      options=(--seconds "$1" --memory-trace)
      shift
    fi
    corpus="${FREELY_SOAK_CORPUS:-.cache/redesign-soak-corpus}"
    if [[ $# == 2 && "$1" == --corpus-dir && -n "$2" ]]; then
      corpus="$2"
    elif [[ $# != 0 ]]; then
      usage >&2
      exit 2
    fi
    if [[ ! -r "$corpus/local.f32" || ! -r "$corpus/remote.f32" ]]; then
      echo 'Supply both PCM files with --corpus-dir or run script/prepare_redesign_soak.sh.' >&2
      exit 1
    fi
    new_report coreml
    SDKROOT="${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}"
    export SDKROOT MACOSX_DEPLOYMENT_TARGET=15.0
    exec caffeinate -i cargo run --locked --release --target aarch64-apple-darwin -p freely-desktop \
      --features freely-mac-host/desktop-release --bin phase2_soak -- \
      --coreml-process --output "$report" --corpus-dir "$corpus" "${options[@]}"
    ;;
  --help|-h) usage ;;
  *) usage >&2; exit 2 ;;
esac
