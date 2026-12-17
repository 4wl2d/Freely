# Windows development

Run the commands below from the repository root in **native PowerShell 7** on
x64 or ARM64 Windows. Use the [pinned Rust toolchain](../../rust-toolchain.toml)
with the matching MSVC target, Visual Studio C++ desktop tools, Windows SDK
10.0.26100.0, LLVM, CMake and Ninja. ARM64 builds use native `clang-cl.exe`.

## Build and run

Keep setup and Cargo commands in the same shell. The initializer checks the
compiler, SDK, CMake and Ninja, configures Whisper and selects GPUI's shader
compiler when available. Pass `-LlvmBinDirectory` to point to a custom LLVM
installation. Debug builds can run without FXC.

```powershell
$arch = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
./script/windows/Initialize-WhisperBuild.ps1 -Architecture $arch
cargo run --locked -p freely-desktop --features whisper-local --bin freely-desktop
```

This starts the [Windows desktop entry point](../../crates/freely-desktop/src/main.rs)
under your current user profile. Exit Freely before replacing a running build.
For local Parakeet, place `onnxruntime.dll` and `onnxruntime_providers_shared.dll`
from the pinned [Windows package](Package.ps1) beside the executable. The isolated speech
worker clears inherited DLL overrides. The MSI bundles these files.
Model weights are separate.

## Test a change

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked --features "freely-desktop/whisper-local,freely-mac-host/desktop-release" -- -D warnings
cargo test --workspace --locked --features "freely-desktop/whisper-local,freely-mac-host/desktop-release"
./script/ci/Test-WindowsPackage.ps1
./script/windows/Test-InstalledCandidateBinding.ps1
```

The PowerShell test uses synthetic files. It checks SDK selection, Cargo
messages and package identity without installing an MSI or opening Freely.
When changing the native compiler or CPU flags, use a fresh Cargo target
directory to avoid reusing cached Whisper CMake output.

The [first-run tests](../../crates/freely-desktop/src/windows/onboarding.rs)
also run on macOS with `cargo test --locked -p freely-desktop --lib windows::onboarding`.
They use temporary profiles and check recovery, source selection and the
optional AI step without opening devices or provider connections.

On disposable hosted Windows runners, [UI Automation](HostedWelcomeProbe.cpp)
checks English and Russian in the installed app. The [meeting smoke test](HostedOwnedMeetingSmoke.ps1)
reopens setup at Audio with a synthetic loopback speech profile, selects
**Transcription only** and observes **Start meeting** without pressing it.
The panel closes before the test replaces the source with an unavailable app.
Only that separate launch attempts a meeting. This verifies navigation,
consent and recovery without recording audio or validating a live provider.

The installed meeting test switches screen privacy off, on and back off
while retaining the same window and session process. The owned-meeting JSON
records the Windows affinity and two independent pixel checks. A desktop
result of `excluded` requires the two-tone background to replace the panel
between visible control frames. Each frame must also show the reversed test
pattern when it moves in front of the panel. A blank desktop, an unverified
pattern or a desktop that never changes under the foreground control cannot
prove omission. The raw counts stay in the report. Independently,
`printWindowTransition` must show `detail/noDetail/detail` in the direct
client render. Neither result covers every recorder or a physical recipient.

[Hosted surface capture](Capture-HostedSurfaces.ps1) saves a PNG and JSON
receipt for each `guide-*` page. These read-only GPUI windows use a synthetic
device list and model state. Their controls are disabled and each frame is
captured from the owned window handle.

## Build an unsigned test MSI

Use the same initialized shell. The example assumes Cargo's default
`target/release` directory. Packaging uses `dotnet`, downloads pinned WiX and ONNX
Runtime archives, and copies the matching Visual C++ runtime. Choose a fresh
output directory for every candidate.

```powershell
./script/windows/Initialize-WhisperBuild.ps1 -Architecture $arch -ForRelease
Import-Module ./script/windows/BuildTools.psm1
Invoke-FreelyDesktopRelease -Architecture $arch
./script/windows/Package.ps1 -Architecture $arch -ReleaseDirectory target/release -OutputDirectory dist/windows-test
```

When upgrading `whisper-rs-sys`, update the Cargo package ID filter and verify
the bundled fallback hash in `Assert-WhisperBindings.ps1`. A native release must
use Windows bindings generated for the selected target.

## Where to make changes

| Task | Start here |
| --- | --- |
| Select the SDK, compiler and Whisper flags | [Initialize-WhisperBuild.ps1](Initialize-WhisperBuild.ps1) |
| Inspect compiler diagnostics, embedded shaders or generated bindings | [BuildTools.psm1](BuildTools.psm1) and [Assert-WhisperBindings.ps1](Assert-WhisperBindings.ps1) |
| Change included files or Start menu shortcuts | [Package.ps1](Package.ps1), [Payload.psm1](Payload.psm1) and [Freely.wxs](Freely.wxs) |
| Validate a candidate or reproduce an evidence mismatch | [PackageEvidence.psm1](PackageEvidence.psm1) and [Test-InstalledCandidateBinding.ps1](Test-InstalledCandidateBinding.ps1) |
| Check install, first render and upgrades | [Test-Installed.ps1](Test-Installed.ps1), [InstalledSmoke.psm1](InstalledSmoke.psm1) and [InstalledUpgrade.ps1](InstalledUpgrade.ps1) |
| Trace the resident panel and meeting child | [ResidentPanelSmoke.ps1](ResidentPanelSmoke.ps1) and [HostedOwnedMeetingSmoke.ps1](HostedOwnedMeetingSmoke.ps1) |
| Validate speech worker and replay evidence | [Test-InstalledSpeechSoak.ps1](Test-InstalledSpeechSoak.ps1) |
| Inspect the hosted Text size check | [HostedTextSizeDiscovery.cpp](HostedTextSizeDiscovery.cpp) and [HostedLiveTextSize.ps1](HostedLiveTextSize.ps1) |

The Text size probe builds as a single C++17 program. Its private
[window checks](text_size/SettingsWindow.h) and [navigation logic](text_size/SettingsRoute.h)
bind [UI Automation controls](text_size/Controls.h) to the Settings process.
The [live test](text_size/LiveScale.h) measures the [original compact panel](text_size/CompactPanel.h)
and restores the initial value. Keep the [receipt](text_size/Evidence.h) and
its PowerShell validator in sync when changing measurements.

Use a disposable Windows profile for installer and upgrade tests. These scripts
can install and uninstall Freely, change the profile or exercise explicit data
cleanup. The [native CI workflow](../../.github/workflows/rust.yml) owns hosted
fixture runs. For trusted signing and acceptance, follow the
[Windows release guide](../../docs/freely-1.0-windows-release.md).
