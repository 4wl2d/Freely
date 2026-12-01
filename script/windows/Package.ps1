# Supply a native Release build of freely-desktop for the requested architecture.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][string]$ReleaseDirectory,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.0.0',
    [string]$OutputDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')

function Expand-PinnedTool {
    param([string]$Name, [string]$Version, [string]$Sha256, [string]$ScratchDirectory)

    $archive = Join-Path $ScratchDirectory "$Name.zip"
    $source = "https://api.nuget.org/v3-flatcontainer/$Name/$Version/$Name.$Version.nupkg"
    Invoke-WebRequest -Uri $source -OutFile $archive -MaximumRetryCount 2 -RetryIntervalSec 2
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $Sha256) {
        throw "SHA-256 mismatch for $Name $Version"
    }
    $directory = Join-Path $ScratchDirectory $Name
    Expand-Archive -LiteralPath $archive -DestinationPath $directory
    $directory
}

function Find-VisualCppRuntime {
    param([string]$Architecture)

    $programFiles32 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $vswhere = Join-Path $programFiles32 'Microsoft Visual Studio/Installer/vswhere.exe'
    $visualStudios = & $vswhere -products '*' -sort -property installationPath
    if ($LASTEXITCODE -ne 0) {
        throw "vswhere failed with exit code $LASTEXITCODE"
    }
    foreach ($visualStudio in $visualStudios) {
        $root = Join-Path $visualStudio 'VC/Redist/MSVC'
        if (!(Test-Path -LiteralPath $root -PathType Container)) { continue }
        $versions = Get-ChildItem -LiteralPath $root -Directory |
            Where-Object Name -match '^\d+\.\d+\.\d+$' |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($version in $versions) {
            $platform = Join-Path $version.FullName $Architecture
            if (!(Test-Path -LiteralPath $platform -PathType Container)) { continue }
            $runtime = Get-ChildItem -LiteralPath $platform -Directory -Filter 'Microsoft.VC*.CRT' |
                Select-Object -First 1
            if ($runtime) { return $runtime }
        }
    }
    throw "Could not find the $Architecture Visual C++ app-local redistributable files"
}

$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$release = (Resolve-Path -LiteralPath $ReleaseDirectory).Path
if (!$OutputDirectory) {
    $OutputDirectory = Join-Path $root 'dist'
}
$output = (New-Item -ItemType Directory -Force -Path $OutputDirectory).FullName
$name = "Freely-$Version-windows-$Architecture"
$scratch = Join-Path ([IO.Path]::GetTempPath()) "freely-package-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $scratch | Out-Null

try {
    $payload = New-Item -ItemType Directory -Path (Join-Path $scratch 'payload')
    $licenses = New-Item -ItemType Directory -Path (Join-Path $payload 'Resources/Licenses')
    $models = New-Item -ItemType Directory -Path (Join-Path $payload 'Resources/Models')

    Copy-Item -LiteralPath (Join-Path $release 'freely-desktop.exe') -Destination $payload
    Get-ChildItem -LiteralPath (Join-Path $root 'Resources/Licenses') -File |
        Copy-Item -Destination $licenses
    Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $licenses 'Freely-LICENSE.txt')
    Copy-Item -LiteralPath (Join-Path $root 'NOTICE') -Destination (Join-Path $licenses 'Freely-NOTICE.txt')
    $notice = Join-Path $root 'THIRD_PARTY_NOTICES.md'
    Copy-Item -LiteralPath $notice -Destination (Join-Path $licenses 'Freely-THIRD-PARTY-NOTICES.md')
    Get-ChildItem -LiteralPath (Join-Path $root 'crates/freely-platform-win/models') -File -Filter '*.json' |
        Copy-Item -Destination $models

    $ortVersion = '1.32.0'
    $ortHash = 'a9150bc2992cbbb6722070da9910e1ffa989a8bfc67bdd5bb8e745ca755641db'
    $ort = Expand-PinnedTool -Name 'microsoft.ml.onnxruntime' -Version $ortVersion -Sha256 $ortHash -ScratchDirectory $scratch
    $ortNative = Join-Path $ort "runtimes/win-$Architecture/native"
    Copy-Item -LiteralPath (Join-Path $ortNative 'onnxruntime.dll') -Destination $payload
    Copy-Item -LiteralPath (Join-Path $ortNative 'onnxruntime_providers_shared.dll') -Destination $payload
    Copy-Item -LiteralPath (Join-Path $ort 'LICENSE') -Destination (Join-Path $licenses 'ONNX-Runtime-LICENSE.txt')
    $ortNotice = Join-Path $ort 'ThirdPartyNotices.txt'
    Copy-Item -LiteralPath $ortNotice -Destination (Join-Path $licenses 'ONNX-Runtime-ThirdPartyNotices.txt')

    # These DLLs are in Visual Studio's app-local distributable CRT directory.
    $crt = Find-VisualCppRuntime -Architecture $Architecture
    Write-Host "Visual C++ app-local CRT: $($crt.FullName)"
    $crtFiles = @('msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll')
    if ($Architecture -eq 'x64') { $crtFiles += 'vcruntime140_1.dll' }
    foreach ($file in $crtFiles) {
        Copy-Item -LiteralPath (Join-Path $crt.FullName $file) -Destination $payload
    }

    Assert-FreelyPayload -Directory $payload -Architecture $Architecture

    $wixVersion = '5.0.2'
    $wixHash = 'f30ef0c74e2a986126539c5780be93ac24e8136eaf723b1937b26272703ae173'
    $wix = Expand-PinnedTool -Name wix -Version $wixVersion -Sha256 $wixHash -ScratchDirectory $scratch
    $wixCli = Join-Path $wix 'tools/net6.0/any/wix.dll'
    $product = Join-Path $PSScriptRoot 'Freely.wxs'
    $candidate = Join-Path $scratch "$name.msi"
    $buildArgs = @('build', $product, '-arch', $Architecture,
        '-d', "PayloadDir=$($payload.FullName)", '-d', "Version=$Version", '-o', $candidate)
    & dotnet $wixCli @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "WiX exited with code $LASTEXITCODE" }

    $fileEntries = @(Get-FreelyPayloadInventory -Directory $payload.FullName)
    $msiSha = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
    [ordered]@{
        schemaVersion = 1
        package = "$name.msi"
        architecture = $Architecture
        onnxRuntime = @{ version = $ortVersion; archiveSha256 = $ortHash }
        wix = @{ version = $wixVersion; archiveSha256 = $wixHash }
        files = $fileEntries
    } | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 (Join-Path $output "$name-components.json")
    "$msiSha  $name.msi" | Set-Content -Encoding ascii (Join-Path $output "$name.msi.sha256")
    Move-Item -LiteralPath $candidate -Destination (Join-Path $output "$name.msi") -Force
}
finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
