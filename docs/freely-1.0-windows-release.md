# Freely Windows release candidates

Build on a trusted checkout of the candidate revision. Use a native x64 Windows
host for x64 and a native ARM64 Windows host for ARM64. Carry the approved Git
commit and tree, Rust toolchain, Windows SDK version, Visual C++ redistribution
version, and build logs into the release record.

The Windows SDK kit is 10.0.26100.0. Set GPUI_FXC_PATH to the absolute path of
the kit's architecture-specific fxc.exe before compiling Release. The Windows
package script uses Visual Studio's app-local redistributable CRT files. Use
files covered by your Visual Studio redistribution terms. Keep the exact CRT
version from the verified build environment for that architecture. The package
script downloads and checks pinned WiX and ONNX Runtime archives.
[Microsoft C++ redistribution](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files?view=msvc-170)

## Build and sign each architecture

Configure a code-signing identity with an accessible private key in the trusted
host's CurrentUser\My certificate store. For a machine-store identity, pass
-SigningCertificateStore LocalMachine. Supply the expected certificate
thumbprint and the HTTPS endpoint of a trusted RFC 3161 timestamp authority
through the release environment.
[Windows certificate stores](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/about/about_certificate_provider)
[Microsoft SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

Set FREELY_RELEASE_ARCHITECTURE to x64 or arm64 and set
FREELY_RELEASE_VC_REDIST_VERSION to the approved version directory name for that
host. Use a dedicated candidate output directory.

~~~powershell
$architecture = $env:FREELY_RELEASE_ARCHITECTURE
$sdk = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Windows Kits/10/bin/10.0.26100.0'
$env:GPUI_FXC_PATH = Join-Path $sdk "$architecture/fxc.exe"
git rev-parse HEAD
git rev-parse 'HEAD^{tree}'
rustc --version --verbose

cargo fmt --all --check
if ($LASTEXITCODE -ne 0) { throw 'Formatting check failed' }
cargo clippy --workspace --all-targets --locked
if ($LASTEXITCODE -ne 0) { throw 'Clippy failed' }
cargo test --workspace --locked
if ($LASTEXITCODE -ne 0) { throw 'Workspace tests failed' }
cargo build --locked --release -p freely-desktop --bin freely-desktop
if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }

$package = @{
    Architecture = $architecture
    ReleaseDirectory = 'target/release'
    OutputDirectory = 'dist/signed-windows'
    VisualCppRedistVersion = $env:FREELY_RELEASE_VC_REDIST_VERSION
    SigningCertificateThumbprint = $env:FREELY_RELEASE_CERTIFICATE_THUMBPRINT
    TimestampUrl = $env:FREELY_RELEASE_TIMESTAMP_URL
}
./script/windows/Package.ps1 @package
~~~

The script signs the staged Freely executable and embeds that file in the MSI.
It then signs the MSI. Both signatures use SHA-256 and RFC 3161 timestamps.
The script verifies embedded signatures, trust, the selected certificate and
timestamps before moving the MSI, SHA-256 receipt and component inventory to the
output directory. Keep the SignTool verification logs with those files. The
component inventory covers the packaged files and their digests. Keep the full
release SBOM alongside it.

## Verify the signed candidate

Carry the three candidate files for the architecture into a clean Windows 11
25H2 or newer test environment with working Direct3D. Use native ARM64 and
native x64 clients for the supported architectures. The test environment must
trust the issuer and timestamp authority through Windows. Keep the expected
certificate thumbprint from the trusted release record.

~~~powershell
$smoke = @{
    Architecture = $env:FREELY_RELEASE_ARCHITECTURE
    PackageDirectory = 'C:/Freely-candidate'
    ExpectedSigningCertificateThumbprint = $env:FREELY_RELEASE_CERTIFICATE_THUMBPRINT
}
./script/windows/Test-Installed.ps1 @smoke
~~~

The smoke checks the MSI receipt and signature, installs the package, verifies
the exact installed files and the Freely executable signature, and checks
native rendering, repaint, packaged ONNX Runtime startup and the two display-sharing
recovery shortcuts. It uninstalls its
test copy. Save the install, launch and uninstall logs and the run report with
the release evidence. Use the signed candidate and exact recorded SHA-256 in
the remaining acceptance scenarios.

PR CI uses the unsigned Package.ps1 mode to exercise packaging on hosted
runners. Keep those outputs in the hosted test artifacts. Publish the files
that passed acceptance only after the release has approval and has been merged.
Keep the preceding signed package and receipts for rollback. To roll back,
export or back up any user data needed for the return, uninstall the current
app, verify the older package's SHA-256 and signature, and install the older
package on the matching architecture.

## Check full-display sharing

Begin **Hide Freely for full-display sharing** during a meeting. From a shell,
run the installed executable with `--display-share-status`. Readiness requires
`active: true`, `ready: true` and `visible_windows: 0`. Repeat during an active
Presentation and verify readiness follows native capture teardown. Capture the
receiver's view separately and confirm the meeting remains active.

After sharing, press Ctrl+Alt+Shift+F8 or choose **Freely End Display Sharing**
in Start. The hidden owner moves to `awaiting_show`. Press Ctrl+Alt+Shift+F9
or choose **Freely Show** to return to the panel. Repeat after terminating and
restarting the owner to verify the saved mode and the two explicit transitions.
