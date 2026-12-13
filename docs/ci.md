# Continuous integration

The [Rust desktop workflow](../.github/workflows/rust.yml) checks pull requests and pushes to main. The required job depends on four native builds. The temporary macOS-only exception for PR #12 is retired.

| Runner | Build and native checks |
| --- | --- |
| macOS 15 and 26, Apple Silicon | Build the launcher, host, panel and session helper, verify the ad hoc DMG and launch from the mounted image. macOS 15 also runs the offline package and speech measurement tests. |
| Windows Server 2025 x64 and Windows 11 ARM64 | Build the native client with embedded GPUI shaders, verify the Whisper bindings and application-local runtime, package an unsigned MSI and exercise upgrade and installed launch. |

All runners check formatting, Clippy and the Rust workspace with Whisper enabled. Hosted credential tests use synthetic items. The package steps retain SHA-256 receipts, a native inventory and Cargo SBOM. See [development commands](../CONTRIBUTING.md) and [prior package evidence](freely-1.0.0-parity.md#hosted-first-launch).

Manual dispatch has separate controls for Windows application loopback, text size, ONNX diagnostics and the LM Studio adapter. Check which jobs actually ran before attributing results to a revision. Live provider approval, screen-reader interaction, real audio devices, recipient visibility and trusted installation require their own evidence. See the [macOS](freely-1.0.0-release.md) and [Windows](freely-1.0-windows-release.md) checklists.
