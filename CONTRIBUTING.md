# Contributing

The Freely 1.0.0 candidate builds from the Rust workspace. The pinned Rust toolchain is in [rust-toolchain.toml](rust-toolchain.toml). Build on Apple Silicon for macOS or on the target Windows architecture with the matching SDK and C++ tools. [Native CI matrix](.github/workflows/rust.yml)

## Build and test on macOS

Install full Xcode and CMake. The run command builds and opens a native Rust Desktop app. Quit a running Freely before opening a new build. Use `--build-only` to keep the current desktop session undisturbed.

~~~sh
./script/build_and_run.sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked --features freely-desktop/whisper-local
./script/test.sh
./script/package.sh --output-dir dist/rust-macos-ci
~~~

Use `./script/build_and_run.sh --release --verify` to check the new host and visible panel. The packaging command writes an ad hoc signed ARM64 DMG and its inventory to a fresh destination. Mount the image and open the app in a test profile. The signed candidate procedure also verifies notarization and Gatekeeper. [Release procedure](docs/freely-1.0.0-release.md)

Run `./script/benchmark.sh --core` for the accelerated four-hour Rust conversation replay. On Apple Silicon, prepare the synthetic PCM files with `./script/prepare_redesign_soak.sh` and install the verified Desktop Parakeet model. Use `./script/benchmark.sh --soak 120` for a short diagnostic or `./script/benchmark.sh --soak` for the full 14,490-second memory gate. Pass `--corpus-dir DIR` to use existing PCM fixtures. Reports go to a new directory under `Benchmarks/results/local/`. These headless replays exclude the native meeting UI and live capture.

The standalone speech comparison package in `Benchmarks/STT` and the macOS QA utilities still use Swift. The desktop app and its test and packaging commands use Rust. See the [earlier Swift preview verification](docs/verification.md) for historical results.

## Build and test on Windows

Configure the native Visual Studio, Windows SDK, LLVM, CMake and Ninja environment for x64 or ARM64. Run the initializer and Cargo commands in the same PowerShell session. The Windows guide includes exact commands for the workspace checks, embedded GPUI shaders, native Whisper bindings and MSI packaging. [Windows build and QA checklist](docs/freely-1.0-windows-release.md)

## Verify a change

- Include the platform and architecture, source revision or installer SHA-256, and the checks you ran.
- Keep fixture, actual capture, live provider, and second-participant evidence tied to their respective runs. Record model and corpus hashes, machine details, and overlapping workloads for benchmarks. [Benchmark methods](docs/benchmarks.md)
- Preserve dependency and model attribution. Keep model weights, corpus audio, private meeting content, credentials and local caches out of commits and public issues.
- Report setup and capture problems with the exact steps, source state, and diagnostic error codes. Review captures and logs for personal data before sharing.

Use the [migration ledger](docs/freely-1.0.0-parity.md) to trace the earlier Swift behavior. Contributions to original project code are made under Apache-2.0.
