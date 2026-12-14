# Configure the native desktop build in the current PowerShell session. Whisper
# and the GPUI shader compiler must use the same pinned Windows SDK as Cargo.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [string]$LlvmBinDirectory,
    [switch]$ExportToGitHub,
    [switch]$ForRelease
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
Import-Module (Join-Path $PSScriptRoot 'BuildTools.psm1')

if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString() -ne $Architecture) {
    throw "Run this script in native $Architecture PowerShell on Windows."
}
if ($ExportToGitHub) {
    if (!$env:GITHUB_ENV -or !$env:GITHUB_PATH) {
        throw 'GITHUB_ENV and GITHUB_PATH are required when exporting from Actions.'
    }
    if (Test-Path Env:WHISPER_DONT_GENERATE_BINDINGS) {
        throw 'Remove WHISPER_DONT_GENERATE_BINDINGS from the job environment. An empty value also skips bindgen.'
    }
}

$sdkVersion = '10.0.26100.0'
$expectedMachine = if ($Architecture -eq 'arm64') { 0xAA64 } else { 0x8664 }
$target = if ($Architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
$rustHost = & rustc --version --verbose
if ($LASTEXITCODE -ne 0 -or $rustHost -cnotcontains "host: $target") {
    throw "Use a native $target Rust toolchain."
}
$vcArchitecture = if ($Architecture -eq 'arm64') { 'arm64' } else { 'amd64' }
$vcComponent = if ($Architecture -eq 'arm64') {
    'Microsoft.VisualStudio.Component.VC.Tools.ARM64'
} else {
    'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'
}

function Get-NativeFile {
    param([string]$Path)

    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) { return }
    $file = Get-Item -LiteralPath $Path
    try {
        if ((Get-PeMachine -File $file) -eq $expectedMachine) { return $file }
    }
    catch {
        Write-Verbose "Skipping a non-PE32+ tool at $Path"
    }
}

function Find-NativeTool {
    param([string]$Name, [string[]]$Candidates)

    $applications = Get-Command -Name $Name -CommandType Application -All -ErrorAction SilentlyContinue
    foreach ($path in (@($Candidates) + @($applications | ForEach-Object Source))) {
        $file = Get-NativeFile -Path $path
        if ($file) { return $file }
    }
    throw "Cannot find native $Architecture $Name. Install it before preparing Whisper."
}

$programFiles32 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
$vswhere = Join-Path $programFiles32 'Microsoft Visual Studio/Installer/vswhere.exe'
if (!(Test-Path -LiteralPath $vswhere -PathType Leaf)) {
    throw 'The Visual Studio Installer is missing vswhere.exe.'
}
$visualStudio = & $vswhere -latest -products '*' -requires $vcComponent -property installationPath
if ($LASTEXITCODE -ne 0 -or !$visualStudio) {
    throw "Cannot find a registered Visual Studio installation with $vcComponent."
}

$vcvars = Join-Path $visualStudio 'VC/Auxiliary/Build/vcvarsall.bat'
if (!(Test-Path -LiteralPath $vcvars -PathType Leaf)) {
    throw "The Visual Studio installation does not contain vcvarsall.bat: $visualStudio"
}
$cmd = Join-Path $env:SystemRoot 'System32/cmd.exe'
$requiredEnvironment = @(
    'INCLUDE', 'LIB', 'LIBPATH', 'VCINSTALLDIR', 'VCToolsInstallDir', 'WindowsSdkDir',
    'WindowsSDKVersion', 'VSCMD_ARG_HOST_ARCH', 'VSCMD_ARG_TGT_ARCH'
)
$readEnvironment = ($requiredEnvironment | ForEach-Object { "set $_" }) -join ' && '
$lines = & $cmd /d /s /c "call `"$vcvars`" $vcArchitecture $sdkVersion >nul && $readEnvironment"
if ($LASTEXITCODE -ne 0) {
    throw "Visual Studio could not prepare native $Architecture with Windows SDK $sdkVersion (exit $LASTEXITCODE)."
}
$developer = @{}
foreach ($line in $lines) {
    if ($line -match '^([^=]+)=(.*)$') { $developer[$Matches[1]] = $Matches[2] }
}
foreach ($name in $requiredEnvironment) {
    if (!$developer[$name]) { throw "The Visual Studio environment did not supply $name." }
}
$hostArchitecture = $developer['VSCMD_ARG_HOST_ARCH'] -replace '^amd64$', 'x64'
$targetArchitecture = $developer['VSCMD_ARG_TGT_ARCH'] -replace '^amd64$', 'x64'
if ($hostArchitecture -ne $Architecture -or $targetArchitecture -ne $Architecture -or
    $developer['WindowsSDKVersion'].TrimEnd('\', '/') -ne $sdkVersion) {
    throw "Expected native $Architecture VC tools with exactly Windows SDK $sdkVersion."
}

$vcBin = Join-Path $developer['VCToolsInstallDir'] "bin/Host$Architecture/$Architecture"
foreach ($tool in 'cl.exe', 'link.exe', 'lib.exe') {
    if (!(Get-NativeFile -Path (Join-Path $vcBin $tool))) {
        throw "The selected Visual Studio tools are missing native $Architecture $tool."
    }
}
$sdkRoot = $developer['WindowsSdkDir']
foreach ($relative in "Include/$sdkVersion/um/windows.h", "Include/$sdkVersion/ucrt/io.h",
    "Lib/$sdkVersion/um/$Architecture/kernel32.lib", "Lib/$sdkVersion/ucrt/$Architecture/ucrt.lib") {
    if (!(Test-Path -LiteralPath (Join-Path $sdkRoot $relative) -PathType Leaf)) {
        throw "The Windows SDK is missing $relative."
    }
}
$sdkBin = Join-Path $sdkRoot "bin/$sdkVersion/$Architecture"
# GPUI 0.2.2 embeds shaders for release builds only. Debug and speech-only
# tests can run on a development machine with no shader compiler.
$fxc = Get-FreelyShaderCompiler -SdkBin (Join-Path $sdkRoot "bin/$sdkVersion") -Architecture $Architecture `
    -Optional:(!$ExportToGitHub -and !$ForRelease)
if ($Architecture -eq 'arm64' -and (
    !(Test-Path -LiteralPath (Join-Path $sdkBin 'rc.exe') -PathType Leaf) -or
    !(Test-Path -LiteralPath (Join-Path $sdkBin 'mt.exe') -PathType Leaf))) {
    # These SDK tools produce resource/manifest data, independent of the code architecture.
    $sdkBin = Join-Path $sdkRoot "bin/$sdkVersion/x64"
}
foreach ($tool in 'rc.exe', 'mt.exe') {
    if (!(Test-Path -LiteralPath (Join-Path $sdkBin $tool) -PathType Leaf)) {
        throw "The pinned Windows SDK is missing $tool in $sdkBin."
    }
}

$llvmDirectories = if ($LlvmBinDirectory) {
    @((Resolve-Path -LiteralPath $LlvmBinDirectory).Path)
} else {
    @(
        (Join-Path $env:ProgramFiles 'LLVM/bin')
        (Join-Path $visualStudio "VC/Tools/Llvm/$Architecture/bin")
        (Join-Path $visualStudio 'VC/Tools/Llvm/bin')
    )
}
$libclang = $null
$compiler = if ($Architecture -eq 'x64') {
    # Visual Studio's C++ headers and native MSVC compiler ship together.
    Get-NativeFile -Path (Join-Path $vcBin 'cl.exe')
} else {
    $null
}
foreach ($directory in $llvmDirectories) {
    $libclang = Get-NativeFile -Path (Join-Path $directory 'libclang.dll')
    if (!$libclang) { continue }
    if ($Architecture -eq 'arm64') {
        $compiler = Get-NativeFile -Path (Join-Path $directory 'clang-cl.exe')
    }
    if ($compiler) { break }
}
if (!$libclang -or !$compiler) {
    $requiredLlvm = if ($Architecture -eq 'arm64') { 'clang-cl.exe and libclang.dll' } else { 'libclang.dll' }
    throw "Cannot find an installed LLVM bin directory with native $Architecture $requiredLlvm. Use -LlvmBinDirectory for a custom official install."
}
if ($Architecture -eq 'arm64') {
    $clangVersion = & $compiler.FullName --version
    if ($LASTEXITCODE -ne 0 -or !($clangVersion -match ('^Target:\s+' + [regex]::Escape($target) + '(?:[0-9.]+)?\s*$'))) {
        throw "clang-cl must target $target by default: $($compiler.FullName)"
    }
}

$cmake = Find-NativeTool -Name 'cmake.exe' -Candidates @(
    (Join-Path $env:ProgramFiles 'CMake/bin/cmake.exe')
    (Join-Path $visualStudio 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe')
)
$ninja = Find-NativeTool -Name 'ninja.exe' -Candidates @(
    (Join-Path $env:SystemDrive 'Tools/Ninja/ninja.exe')
    (Join-Path $visualStudio 'Common7/IDE/CommonExtensions/Microsoft/CMake/Ninja/ninja.exe')
)

$configured = [ordered]@{}
foreach ($name in $requiredEnvironment) { $configured[$name] = $developer[$name] }
if ($fxc) { $configured['GPUI_FXC_PATH'] = $fxc }
$configured['CMAKE'] = $cmake.FullName
$configured['CMAKE_GENERATOR'] = 'Ninja'
$configured['CMAKE_C_COMPILER'] = $compiler.FullName.Replace('\', '/')
$configured['CMAKE_CXX_COMPILER'] = $configured['CMAKE_C_COMPILER']
$configured['CMAKE_MAKE_PROGRAM'] = $ninja.FullName.Replace('\', '/')
$configured['CMAKE_RC_COMPILER'] = (Join-Path $sdkBin 'rc.exe').Replace('\', '/')
$configured['CMAKE_MT'] = (Join-Path $sdkBin 'mt.exe').Replace('\', '/')
$configured['LIBCLANG_PATH'] = $libclang.FullName
$configured["BINDGEN_EXTRA_CLANG_ARGS_$target"] = "--target=$target"
# cc passes this through to CMake along with the build script's existing flags.
# GGUF uses try/catch and requires C++ stack unwinding on both compilers.
$configured["CXXFLAGS_$target"] = '/EHsc'
$configured['GGML_NATIVE'] = 'OFF'
$configured['GGML_CPU_ALL_VARIANTS'] = 'OFF'
if ($Architecture -eq 'x64') {
    # Turning off -march=native alone can enable instruction-set defaults.
    foreach ($feature in 'SSE42', 'AVX', 'AVX_VNNI', 'AVX2', 'BMI2', 'FMA', 'F16C',
        'AVX512', 'AVX512_VBMI', 'AVX512_VNNI', 'AVX512_BF16', 'AMX_TILE', 'AMX_INT8', 'AMX_BF16') {
        $configured["GGML_$feature"] = 'OFF'
    }
}
$toolPaths = @($vcBin, $sdkBin, $libclang.DirectoryName, $cmake.DirectoryName, $ninja.DirectoryName) |
    Select-Object -Unique
$entries = foreach ($name in $configured.Keys) {
    $value = $configured[$name]
    if ($value -match '[\r\n]') { throw "The validated environment has an invalid $name value." }
    "$name=$value"
}
foreach ($path in $toolPaths) {
    if ($path -match '[\r\n]') { throw 'A validated build tool path contains a newline.' }
}

Remove-Item Env:WHISPER_DONT_GENERATE_BINDINGS -ErrorAction SilentlyContinue
foreach ($name in $configured.Keys) {
    [Environment]::SetEnvironmentVariable($name, $configured[$name], [EnvironmentVariableTarget]::Process)
}
$env:PATH = ($toolPaths -join ';') + ';' + $env:PATH
if ($ExportToGitHub) {
    Add-Content -LiteralPath $env:GITHUB_ENV -Value $entries -Encoding utf8
    # Actions prepends later path entries first. Keep the local tool ordering.
    [array]::Reverse($toolPaths)
    Add-Content -LiteralPath $env:GITHUB_PATH -Value $toolPaths -Encoding utf8
}

Write-Host "Whisper toolchain: $target, Windows SDK $sdkVersion, $visualStudio"
Write-Host "C/C++ compiler: $($compiler.FullName)"
Write-Host "libclang: $($libclang.FullName)"
Write-Host "CMake: $($cmake.FullName), Ninja: $($ninja.FullName)"
if ($fxc) { Write-Host "GPUI shader compiler: $fxc" }
else { Write-Host 'GPUI shader compiler unavailable in this SDK. Use a debug build.' }
