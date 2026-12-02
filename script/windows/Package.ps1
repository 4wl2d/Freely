# Supply a native Release build of freely-desktop for the requested architecture.
[CmdletBinding(DefaultParameterSetName = 'Unsigned')]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][string]$ReleaseDirectory,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.0.0',
    [string]$OutputDirectory,
    [Parameter(ParameterSetName = 'Unsigned')]
    [Parameter(Mandatory, ParameterSetName = 'Signed')]
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$VisualCppRedistVersion,
    [Parameter(Mandatory, ParameterSetName = 'Signed')]
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$SigningCertificateThumbprint,
    [Parameter(ParameterSetName = 'Signed')]
    [ValidateSet('CurrentUser', 'LocalMachine')][string]$SigningCertificateStore = 'CurrentUser',
    [Parameter(Mandatory, ParameterSetName = 'Signed')]
    [ValidateScript({
        $_.IsAbsoluteUri -and $_.Scheme -eq 'https' -and !$_.UserInfo -and !$_.Query -and !$_.Fragment
    })]
    [uri]$TimestampUrl
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')

$signed = $PSCmdlet.ParameterSetName -eq 'Signed'
if ($signed) {
    Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
    Assert-FreelySigningCertificate -Thumbprint $SigningCertificateThumbprint -Store $SigningCertificateStore
    $signing = @{
        SignTool = Get-FreelySignTool
        Thumbprint = $SigningCertificateThumbprint
        Store = $SigningCertificateStore
        TimestampUrl = $TimestampUrl
    }
}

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
    param([string]$Architecture, [string]$RequiredVersion)

    $programFiles32 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $vswhere = Join-Path $programFiles32 'Microsoft Visual Studio/Installer/vswhere.exe'
    $visualStudios = & $vswhere -products '*' -sort -property installationPath
    if ($LASTEXITCODE -ne 0) {
        throw "vswhere failed with exit code $LASTEXITCODE"
    }
    foreach ($visualStudio in $visualStudios) {
        $root = Join-Path $visualStudio 'VC/Redist/MSVC'
        if (!(Test-Path -LiteralPath $root -PathType Container)) { continue }
        $versions = Get-ChildItem -LiteralPath $root -Directory | Where-Object {
            $_.Name -match '^\d+\.\d+\.\d+$' -and (!$RequiredVersion -or $_.Name -eq $RequiredVersion)
        } | Sort-Object { [version]$_.Name } -Descending
        foreach ($version in $versions) {
            $platform = Join-Path $version.FullName $Architecture
            if (!(Test-Path -LiteralPath $platform -PathType Container)) { continue }
            $runtime = Get-ChildItem -LiteralPath $platform -Directory -Filter 'Microsoft.VC*.CRT' |
                Select-Object -First 1
            if ($runtime) { return $runtime }
        }
    }
    if ($RequiredVersion) {
        throw "Visual C++ app-local redistributable version $RequiredVersion is missing for $Architecture"
    }
    throw "Could not find the $Architecture Visual C++ app-local redistributable files"
}

function Open-FreelyPackageLock {
    param([string]$Output, [string]$Name)

    # Reuse the same lock file across runs. Closing the handle releases the lock.
    $path = Join-Path $Output ".$($Name.ToLowerInvariant()).package.lock"
    [IO.File]::Open($path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
}

function Assert-FreelyPackageOutputsAbsent {
    param([string]$Output, [string]$Name)

    foreach ($file in @("$Name-components.json", "$Name.msi", "$Name.msi.sha256")) {
        $path = Join-Path $Output $file
        if (Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue) {
            throw "Refusing to replace an existing package output: $path"
        }
    }
}

function Publish-FreelyPackageFiles {
    param(
        [string]$Output, [string]$Inventory, [string]$Receipt,
        [string]$Candidate, [string]$MsiSha256
    )

    # Keep the completed outputs beside their final paths so each move stays on one volume.
    $stage = (New-Item -ItemType Directory -Path (Join-Path $Output ".freely-package-$([guid]::NewGuid())")).FullName
    try {
        # The installed smoke opens the MSI before looking for its sidecars.
        $entries = foreach ($source in @($Inventory, $Receipt, $Candidate)) {
            $file = [IO.Path]::GetFileName($source)
            $staged = Join-Path $stage $file
            [IO.File]::Copy($source, $staged, $false)
            $sha = (Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash
            if ($source -ceq $Candidate -and $sha -ine $MsiSha256) {
                throw 'The staged MSI does not match the package checksum.'
            }
            @{
                Staged = $staged
                Target = Join-Path $Output $file
                Sha256 = $sha
            }
        }
        $published = @()
        try {
            foreach ($entry in $entries) {
                [IO.File]::Move($entry.Staged, $entry.Target, $false)
                $published += $entry
            }
        }
        catch {
            [array]::Reverse($published)
            foreach ($entry in $published) {
                try {
                    $item = Get-Item -LiteralPath $entry.Target -Force -ErrorAction SilentlyContinue
                    if (!$item) { continue }
                    if ($item -isnot [IO.FileInfo] -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                        (Get-FileHash -LiteralPath $entry.Target -Algorithm SHA256).Hash -cne $entry.Sha256) {
                        Write-Warning "Package rollback left a changed path intact: $($entry.Target)" -WarningAction Continue
                        continue
                    }
                    [IO.File]::Delete($entry.Target)
                }
                catch {
                    Write-Warning "Package rollback failed for $($entry.Target). $($_.Exception.Message)" -WarningAction Continue
                }
            }
            throw
        }
    }
    finally {
        try {
            Remove-Item -LiteralPath $stage -Recurse -Force
        }
        catch {
            Write-Warning "Could not remove package staging directory $stage. $($_.Exception.Message)" -WarningAction Continue
        }
    }
}

$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$release = (Resolve-Path -LiteralPath $ReleaseDirectory).Path
if (!$OutputDirectory) {
    $OutputDirectory = Join-Path $root 'dist'
}
$output = (New-Item -ItemType Directory -Force -Path $OutputDirectory).FullName
$name = "Freely-$Version-windows-$Architecture"
$lock = Open-FreelyPackageLock -Output $output -Name $name
$scratch = $null

try {
    Assert-FreelyPackageOutputsAbsent -Output $output -Name $name
    $scratchPath = Join-Path ([IO.Path]::GetTempPath()) "freely-package-$([guid]::NewGuid())"
    $scratch = (New-Item -ItemType Directory -Path $scratchPath).FullName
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
    $crt = Find-VisualCppRuntime -Architecture $Architecture -RequiredVersion $VisualCppRedistVersion
    Write-Host "Visual C++ app-local CRT: $($crt.FullName)"
    $crtFiles = @('msvcp140.dll', 'msvcp140_1.dll', 'vcruntime140.dll')
    if ($Architecture -eq 'x64') { $crtFiles += 'vcruntime140_1.dll' }
    foreach ($file in $crtFiles) {
        Copy-Item -LiteralPath (Join-Path $crt.FullName $file) -Destination $payload
    }

    Assert-FreelyPayload -Directory $payload -Architecture $Architecture
    if ($signed) {
        $desktop = Join-Path $payload 'freely-desktop.exe'
        $exeSignature = Set-FreelyAuthenticode @signing -Path $desktop
    }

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

    if ($signed) {
        $msiSignature = Set-FreelyAuthenticode @signing -Path $candidate
    }

    $fileEntries = @(Get-FreelyPayloadInventory -Directory $payload.FullName)
    $msiSha = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
    $inventory = [ordered]@{
        schemaVersion = 1
        package = "$name.msi"
        architecture = $Architecture
        onnxRuntime = @{ version = $ortVersion; archiveSha256 = $ortHash }
        wix = @{ version = $wixVersion; archiveSha256 = $wixHash }
        visualCppRedistVersion = $crt.Parent.Parent.Name
        files = $fileEntries
    }
    if ($signed) {
        $inventory.authenticode = [ordered]@{
            fileDigest = 'SHA256'
            timestampDigest = 'SHA256'
            executable = $exeSignature
            installer = $msiSignature
        }
    }
    $inventoryPath = Join-Path $scratch "$name-components.json"
    $receiptPath = Join-Path $scratch "$name.msi.sha256"
    $inventory | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 $inventoryPath
    [IO.File]::WriteAllText($receiptPath, "$msiSha  $name.msi`n", [Text.Encoding]::ASCII)
    Publish-FreelyPackageFiles -Output $output -Inventory $inventoryPath -Receipt $receiptPath `
        -Candidate $candidate -MsiSha256 $msiSha
}
finally {
    try {
        if ($scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
    }
    finally {
        $lock.Dispose()
    }
}
