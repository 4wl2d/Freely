#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedRevision,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedSourceTree,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$VisualCppRedistVersion,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$SigningCertificateThumbprint,
    [ValidateSet('CurrentUser', 'LocalMachine')][string]$SigningCertificateStore = 'CurrentUser',
    [Parameter(Mandatory)][ValidateScript({
        $_.IsAbsoluteUri -and $_.Scheme -eq 'https' -and !$_.UserInfo -and !$_.Query -and !$_.Fragment
    })][uri]$TimestampUrl,
    [string]$LlvmBinDirectory,
    [switch]$PreflightOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$architecture = $Architecture.ToLowerInvariant()
$target = if ($architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
$version = '1.1.0'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$git = (Get-Command git -CommandType Application | Select-Object -First 1).Source

function Assert-ReviewedCheckout {
    $revision = & $git -C $root rev-parse --verify 'HEAD^{commit}'
    if ($LASTEXITCODE -ne 0 -or $revision -ine $ExpectedRevision) {
        throw "The checkout HEAD does not match the reviewed revision $ExpectedRevision."
    }
    $tree = & $git -C $root rev-parse --verify 'HEAD^{tree}'
    if ($LASTEXITCODE -ne 0 -or $tree -ine $ExpectedSourceTree) {
        throw "The checkout tree does not match the reviewed tree $ExpectedSourceTree."
    }
    $status = & $git -C $root status --porcelain=v1 --untracked-files=all --ignore-submodules=none
    if ($LASTEXITCODE -ne 0 -or $status) {
        throw 'Use a clean checkout of the reviewed Freely source.'
    }
}

Assert-ReviewedCheckout
if (![IO.Path]::IsPathFullyQualified($OutputDirectory)) {
    throw 'OutputDirectory must be an absolute path to a new candidate directory.'
}
$output = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($OutputDirectory))
if (Get-Item -LiteralPath $output -Force -ErrorAction SilentlyContinue) {
    throw "Refusing to replace an existing candidate directory: $output"
}
$parent = [IO.Path]::GetDirectoryName($output)
if (!$parent -or !(Test-Path -LiteralPath $parent -PathType Container)) {
    throw 'The candidate directory parent must already exist.'
}
$stage = Join-Path $parent ".freely-signed-build-$([guid]::NewGuid())"
foreach ($path in @($output, $stage)) {
    if ($path.StartsWith($root + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        & $git -C $root check-ignore --quiet -- ($path + [IO.Path]::DirectorySeparatorChar)
        if ($LASTEXITCODE -ne 0) { throw 'Keep candidate outputs outside the checkout or in an ignored directory.' }
    }
}
if (!$IsWindows -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ine $architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString() -ine $architecture) {
    throw "Run this entrypoint in native $architecture PowerShell on Windows."
}

Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
Import-Module (Join-Path $PSScriptRoot 'BuildTools.psm1')
Assert-FreelySigningCertificate -Thumbprint $SigningCertificateThumbprint -Store $SigningCertificateStore
$signTool = Get-FreelySignTool
$crt = Find-VisualCppRuntime -Architecture $architecture -RequiredVersion $VisualCppRedistVersion
$python = (Get-Command python -CommandType Application | Select-Object -First 1).Source
$toolchain = & $python -B -c 'import pathlib, sys, tomllib; print(tomllib.loads(pathlib.Path(sys.argv[1]).read_text())[sys.argv[2]][sys.argv[3]])' (Join-Path $root 'rust-toolchain.toml') toolchain channel
if ($LASTEXITCODE -ne 0) { throw 'Python 3.11 or newer is required to generate release receipts.' }
$null = Get-Command dotnet -CommandType Application

Push-Location -LiteralPath $root
try {
    $env:RUSTUP_AUTO_INSTALL = '0'
    $whisperSetup = @{ Architecture = $architecture; ForRelease = $true }
    if ($LlvmBinDirectory) { $whisperSetup.LlvmBinDirectory = $LlvmBinDirectory }
    & (Join-Path $PSScriptRoot 'Initialize-WhisperBuild.ps1') @whisperSetup
    $sdkVersion = $env:WindowsSDKVersion.TrimEnd('\', '/')
    $cargo = (Get-Command cargo -CommandType Application | Select-Object -First 1).Source
    $rustVersion = & rustc --version --verbose
    if ($LASTEXITCODE -ne 0 -or $rustVersion -cnotcontains "release: $toolchain") {
        throw "Use the reviewed Rust $toolchain toolchain."
    }
    Write-Host "Reviewed revision $ExpectedRevision and tree $ExpectedSourceTree for $target."
    Write-Host "Signing identity $SigningCertificateThumbprint in $SigningCertificateStore\My"
    Write-Host "SignTool $signTool"
    Write-Host "Approved VC CRT $($crt.FullName)"
    if ($PreflightOnly) { return }

    $null = New-Item -ItemType Directory -Path $stage
    $candidate = (New-Item -ItemType Directory -Path (Join-Path $stage 'candidate')).FullName
    $targetDirectory = Join-Path $stage 'target'
    $evidence = (New-Item -ItemType Directory -Path (Join-Path $candidate 'build')).FullName
    Start-Transcript -LiteralPath (Join-Path $evidence 'build.log') -NoClobber | Out-Null
    try {
        Write-Host "Building reviewed revision $ExpectedRevision, tree $ExpectedSourceTree, target $target"
        Write-Host "Windows SDK $sdkVersion"
        Write-Host "VC CRT $($crt.FullName)"
        Write-Host "FXC $env:GPUI_FXC_PATH"
        $rustVersion | Out-Host
        & $cargo fmt --all --check
        if ($LASTEXITCODE -ne 0) { throw 'Formatting check failed.' }

        $cargoOptions = @('--locked', '--target', $target, '--target-dir', $targetDirectory,
            '--features', 'freely-desktop/whisper-local')
        & $cargo clippy --workspace --all-targets @cargoOptions
        if ($LASTEXITCODE -ne 0) { throw 'Clippy failed.' }
        & $cargo test --workspace @cargoOptions
        if ($LASTEXITCODE -ne 0) { throw 'Workspace tests failed.' }

        $release = Join-Path $targetDirectory "$target/release"
        Invoke-FreelyDesktopRelease -Architecture $architecture -Cargo $cargo -CargoOptions $cargoOptions `
            -ReleaseDirectory $release -EvidenceDirectory $evidence

        Assert-ReviewedCheckout
        $package = @{
            Architecture = $architecture
            Version = $version
            ReleaseDirectory = $release
            OutputDirectory = $candidate
            VisualCppRedistVersion = $VisualCppRedistVersion
            SigningCertificateThumbprint = $SigningCertificateThumbprint
            SigningCertificateStore = $SigningCertificateStore
            TimestampUrl = $TimestampUrl
        }
        & (Join-Path $PSScriptRoot 'Package.ps1') @package
        & $python (Join-Path $root 'script/release_sbom.py') --target $target --directory $candidate --version $version
        if ($LASTEXITCODE -ne 0) { throw 'Signed package provenance and SBOM generation failed.' }

        $receipt = Join-Path $candidate "Freely-$version-windows-$architecture-provenance.json"
        $provenance = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
        if ($provenance.sourceRevision -ine $ExpectedRevision -or $provenance.sourceTree -ine $ExpectedSourceTree -or
            $provenance.target -cne $target) {
            throw 'The signed package provenance does not match the reviewed source and native target.'
        }
        $provenanceSha256 = (Get-FileHash -LiteralPath $receipt -Algorithm SHA256).Hash.ToLowerInvariant()
        Assert-ReviewedCheckout
    }
    finally {
        Stop-Transcript | Out-Null
    }
    [IO.Directory]::Move($candidate, $output)
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "Signed candidate and build evidence: $output"
    Write-Host "ExpectedSourceTree=$($provenance.sourceTree)"
    Write-Host "ExpectedProvenanceSha256=$provenanceSha256"
}
catch {
    if (Test-Path -LiteralPath $stage -PathType Container) {
        Write-Warning "The incomplete build and logs remain in staging: $stage"
    }
    throw
}
finally {
    Pop-Location
}
