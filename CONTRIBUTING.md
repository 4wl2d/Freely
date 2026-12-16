# Contributing to Freely

Freely is a Rust workspace with GPUI desktop clients for macOS and Windows.
Start with a focused test from the repository root. A change to how questions
are detected or when a meeting pauses needs neither a model download nor a
running desktop.

```sh
cargo test --locked -p freely-core
cargo test --locked -p freely-app --test coordinator_tests meeting::pause
```

Use the [pinned Rust toolchain](rust-toolchain.toml) with rustfmt and Clippy.
With rustup, running `rustup show` in the checkout selects the pinned version.
Use the native SDK for your host. Run Cargo from the repository root so it
uses the checked-in [lockfile](Cargo.lock).

## Find the right code

| If you are changing… | Start with… | Check it with… |
| --- | --- | --- |
| Transcript corrections, questions or prompt selection | [Conversation engine](crates/freely-core/src/engine.rs) | `cargo test --locked -p freely-core` |
| Start, pause, recovery or end | [Session coordinator](crates/freely-app/src/session.rs) | [Meeting scenarios](crates/freely-app/tests/meeting) |
| Answers, retry, cancellation or screen consent | [Generation coordinator](crates/freely-app/src/generation.rs) | [Answer scenarios](crates/freely-app/tests/answers) |
| A panel control | [Shared controls](crates/freely-desktop/src/ui), [Mac panel](crates/freely-desktop/src/bin/freely_mac_panel) and [Windows shell](crates/freely-desktop/src/windows_app) | Exercise the command, keyboard shortcut and accessibility action |
| Speech capture, gaps or decoding | [Audio pipeline](crates/freely-audio/src/pipeline.rs) and [local recognizers](crates/freely-stt/src) | `cargo test --locked -p freely-audio -p freely-stt` |
| A network service | [Connection setup](crates/freely-desktop/src/connections), [speech](crates/freely-cloud-stt/src) or [answers](crates/freely-llm/src) | `cargo test --locked -p freely-cloud-stt -p freely-llm` |
| A saved choice or credential | [Preferences and native stores](docs/integration-settings.md) | `cargo test --locked -p freely-storage` |
| A build, installer or benchmark | [CI](docs/ci.md), [Windows tools](script/windows/README.md) and [measurement guide](Benchmarks/STT/README.md) | Use the corresponding offline fixture suite before an installed test |

The [architecture guide](docs/architecture.md) traces startup, audio, a single
answer and shutdown. Follow [Clarify through both desktop clients](docs/architecture.md#trace-a-change-to-clarify)
for a first UI change. The [debugging guide](docs/debugging.md) connects symptoms
to observable state. For API docs, run `cargo doc --workspace --locked --no-deps`
and open `target/doc/freely_app/index.html`.

## Build and test on macOS

Use an Apple Silicon Mac running macOS 15 or later. Select a full Xcode
installation with its SDK and Metal tools. Put CMake on `PATH` or set `CMAKE`
to its executable. The scripts also recognize CMake.app and a single CMake
installation under a configured Android SDK. They use Xcode's libclang to
generate the local Whisper bindings.

```sh
./script/build_and_run.sh --build-only
./script/test.sh --check
./script/build_and_run.sh --verify
```

The first command prints the path to a new ad hoc signed `Freely.app` and
leaves running apps alone. The second checks formatting, denies Clippy
warnings and runs the locked workspace tests with the product features.
Use `./script/test.sh` for just the tests. A trailing filter such as
`./script/test.sh answers::screen` narrows the test names.

For native testing while you work, use the [silent macOS guest](docs/isolated-macos-tests.md) with the bundle from the first command. It captures the real GPUI windows and exercises menu commands and system shortcuts on its own desktop.

The last command opens the new build and verifies its host and visible panel.
Finish any active meeting and quit Freely first. Add `--release` for optimized
binaries. Use the script so the launcher can find its helpers and model
manifest inside the bundle. The `freely-desktop` executable is the Windows entry
point.

For an unsigned distribution check, choose a fresh destination and run
`./script/package.sh --output-dir dist/local-qa`. It creates an ad hoc DMG,
SHA-256 and file inventory. The [release procedure](docs/freely-1.0.0-release.md)
covers Developer ID signing, notarization and testing the installed product.

## Build and test on Windows

Use native PowerShell 7 and the MSVC Rust toolchain for your Windows x64 or
ARM64 host. Install the Visual Studio C++ desktop tools, Windows SDK
10.0.26100.0, LLVM, Ninja and CMake. Run setup and Cargo in the same shell.

```powershell
$arch = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
./script/windows/Initialize-WhisperBuild.ps1 -Architecture $arch
cargo run --locked -p freely-desktop --features whisper-local
```

The [Windows development guide](script/windows/README.md) covers the test
commands, local ONNX Runtime DLLs, GPUI shaders and unsigned MSI. Use a fresh
Cargo target directory when changing native compilers. Keep [signed installer
acceptance](docs/freely-1.0-windows-release.md) separate from local builds.

## Verify a change

The Python suites use Python 3.11 or later. On macOS these commands check the
package scripts, synthetic desktop diagnostics and benchmark scorers offline.
They leave installed profiles alone.

```sh
python3 -m unittest discover -s script -p 'test_*.py'
python3 -m unittest discover -s Benchmarks/MacPreview -p 'test_*.py'
bash Benchmarks/STT/run.sh test
```

See the [measurement guide](Benchmarks/STT/README.md) for portable scorer
tests. For a Rust or GPUI change, use this checklist.

1. Add a focused behavior test where the decision lives. For asynchronous
   work, also exercise cancellation, a replacement owner or a late result.
   Use temporary profiles, generated audio and loopback providers by default.
2. Run the relevant native checks above. A GPUI change needs a pass through
   both platforms' wiring, including disabled actions, keyboard focus,
   accessibility, text scaling and English and Russian labels.
3. Record the OS, architecture, revision or artifact hash, commands, skipped
   tests and any remaining manual checks. Distinguish fixtures from real
   devices, external services and another participant's view. Use the
   [CI matrix](docs/ci.md) to see which checks run on a pull request.

The ordinary tests need no live account, microphone, paid requests or model
weights. Some opt-in tests write disposable credentials or start a local
inference server. Read each test before enabling it. Review logs before
sharing them. Keep accounts, keys, meeting content, personal captures, model
weights and corpus audio out of commits and issues.

Keep [third-party notices](THIRD_PARTY_NOTICES.md) and model attribution intact.
Contributions to original project code are made under [Apache-2.0](LICENSE).
