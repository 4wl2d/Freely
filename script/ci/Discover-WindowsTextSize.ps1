# Read-only diagnostic on the hosted ARM64 client.
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
    throw 'Text size discovery requires the disposable GitHub-hosted Windows client.'
}
$directory = (New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP 'freely-text-size-discovery')).FullName
$receipt = Join-Path $directory 'settings-text-size.json'
$incomplete = @{ schemaVersion = 1; status = 'failed'; reason = 'probeDidNotProduceReceipt'; settingWritten = $false; controls = @() }
$incomplete | ConvertTo-Json -Compress | Set-Content -LiteralPath $receipt -Encoding utf8
$os = Get-CimInstance Win32_OperatingSystem
if ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26200 -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine 'Arm64' -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine 'Arm64') {
    throw 'Text size discovery requires native ARM64 PowerShell on a Windows 11 25H2 or newer client.'
}
$registration = @{
    currentUserPackage = 'queryUnavailable'
    settingsApplication = 'notChecked'
    msSettingsProtocol = 'notChecked'
}
$packaged = $env:FREELY_TEXT_SIZE_PACKAGED_ACTIVATION -ceq 'true'
$activationIdentity = ''
$reader = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
if (Test-Path -LiteralPath $reader -PathType Leaf) {
    try {
        $identityOption = @(if ($packaged) { '-IncludeActivationIdentity' })
        $details = & $reader -NoProfile -NonInteractive -File ./script/windows/Read-HostedSettingsRegistration.ps1 @identityOption 2>$null
        if ($LASTEXITCODE -eq 0) {
            $candidate = $details | ConvertFrom-Json -AsHashtable
            if ($candidate['currentUserPackage'] -cin @('queryUnavailable', 'notFound', 'ambiguous', 'matched') -and
                $candidate['settingsApplication'] -cin @('notChecked', 'manifestUnavailable', 'notFound', 'ambiguous', 'matched') -and
                $candidate['msSettingsProtocol'] -cin @('notChecked', 'notDeclared', 'ambiguous', 'differentHandler', 'matchedDeclaration')) {
                foreach ($key in @('currentUserPackage', 'settingsApplication', 'msSettingsProtocol')) {
                    $registration[$key] = $candidate[$key]
                }
                if ($packaged -and $registration.currentUserPackage -ceq 'matched' -and
                    $registration.settingsApplication -ceq 'matched') {
                    $activationIdentity = [string]$candidate['activationIdentity']
                }
            }
        }
    }
    catch {
        # Only the fixed outcome is retained if Appx or its reader is unavailable.
    }
}
$incomplete.settingsRegistration = $registration
$incomplete | ConvertTo-Json -Depth 5 -Compress | Set-Content -LiteralPath $receipt -Encoding utf8
$source = (Resolve-Path -LiteralPath ./script/windows/HostedTextSizeDiscovery.cpp).Path
$probe = Join-Path $directory 'HostedTextSizeDiscovery.exe'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$studio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.ARM64 -property installationPath
if ($LASTEXITCODE -ne 0 -or !$studio) { throw 'Native ARM64 Visual Studio C++ tools are unavailable.' }
$vcvars = Join-Path $studio 'VC/Auxiliary/Build/vcvarsall.bat'
if (!(Test-Path -LiteralPath $vcvars -PathType Leaf)) { throw 'The Visual Studio ARM64 environment script is missing.' }
$build = Join-Path $directory 'compile.cmd'
@"
@echo off
call "$vcvars" arm64 10.0.26100.0
if errorlevel 1 exit /b %errorlevel%
if /i not "%VSCMD_ARG_HOST_ARCH%"=="arm64" exit /b 1
if /i not "%VSCMD_ARG_TGT_ARCH%"=="arm64" exit /b 1
if /i not "%WindowsSDKVersion%"=="10.0.26100.0\" if /i not "%WindowsSDKVersion%"=="10.0.26100.0" exit /b 1
"%VCToolsInstallDir%bin\Hostarm64\arm64\cl.exe" /nologo /std:c++17 /EHsc /utf-8 /W4 /WX /MT "/Fe:$probe" "$source" ole32.lib oleaut32.lib shell32.lib user32.lib
exit /b %errorlevel%
"@ | Set-Content -LiteralPath $build -Encoding ascii
Push-Location -LiteralPath $directory
try {
    & (Join-Path $env:SystemRoot 'System32/cmd.exe') /d /c $build
    if ($LASTEXITCODE -ne 0) { throw "Text size discovery probe build exited $LASTEXITCODE." }
}
finally { Pop-Location }
Import-Module ./script/windows/Payload.psm1
if ((Get-PeMachine -File (Get-Item -LiteralPath $probe)) -ne 0xAA64) {
    throw 'Expected a native ARM64 Text size discovery probe.'
}
$PSNativeCommandUseErrorActionPreference = $false
if ($packaged) {
    $report = $activationIdentity | & $probe --packaged-launch
}
else {
    $report = & $probe
}
$exitCode = $LASTEXITCODE
$result = $report | ConvertFrom-Json -AsHashtable
if ($result.schemaVersion -ne 1 -or $result.status -cnotin @('observed', 'noOp', 'failed') -or
    $result.settingWritten -isnot [bool] -or $result.settingWritten) {
    throw 'Text size discovery did not yield a valid read-only receipt.'
}
$result.settingsRegistration = $registration
$result | ConvertTo-Json -Depth 5 -Compress | Set-Content -LiteralPath $receipt -Encoding utf8
if ($exitCode -ne 0 -or $result.status -ceq 'failed') {
    throw "Text size discovery failed (exit $exitCode). See the discovery receipt."
}
Write-Host "Text size discovery $($result.status), $($result.reason), cleanup $($result.cleanup)"
# A missing settings app is recorded in the receipt, not a shell failure.
exit 0
