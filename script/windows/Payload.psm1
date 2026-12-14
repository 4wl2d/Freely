Set-StrictMode -Version Latest

function Get-PeMachine {
    param([Parameter(Mandatory)][System.IO.FileInfo]$File)

    $reader = [IO.BinaryReader]::new($File.OpenRead())
    try {
        if ($reader.BaseStream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) {
            throw "Missing DOS header in $($File.FullName)"
        }
        $reader.BaseStream.Position = 0x3C
        $offset = $reader.ReadUInt32()
        if ($offset -lt 64 -or $offset -gt $reader.BaseStream.Length - 26) {
            throw "Invalid PE header location in $($File.FullName)"
        }
        $reader.BaseStream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x4550) {
            throw "Missing PE header in $($File.FullName)"
        }
        $machine = $reader.ReadUInt16()
        $reader.BaseStream.Position = $offset + 24
        if ($reader.ReadUInt16() -ne 0x20B) {
            throw "Expected PE32+ binary in $($File.FullName)"
        }
        $machine
    }
    finally {
        $reader.Dispose()
    }
}

function Assert-FreelyPayload {
    param(
        [Parameter(Mandatory)][string]$Directory,
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
        [ValidateNotNullOrEmpty()][object[]]$ExpectedFiles
    )

    $required = @(
        'freely-desktop.exe'
        'onnxruntime.dll'
        'onnxruntime_providers_shared.dll'
        'vcruntime140.dll'
        'msvcp140.dll'
        'msvcp140_1.dll'
        'Resources/Licenses/Freely-LICENSE.txt'
        'Resources/Licenses/Freely-NOTICE.txt'
        'Resources/Licenses/Freely-THIRD-PARTY-NOTICES.md'
        'Resources/Licenses/AccessKit-MIT.txt'
        'Resources/Licenses/ONNX-Runtime-LICENSE.txt'
        'Resources/Licenses/ONNX-Runtime-ThirdPartyNotices.txt'
        'Resources/Licenses/Parakeet-TDT-v3-NOTICE.txt'
        'Resources/Licenses/Whisper-LICENSES.txt'
        'Resources/Models/nemo128-onnx.json'
        'Resources/Models/parakeet-v3-sherpa-onnx-int8.json'
    )
    if ($Architecture -eq 'x64') {
        $required += 'vcruntime140_1.dll'
    }
    foreach ($name in $required) {
        $path = Join-Path $Directory $name
        if (!(Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
            throw "Missing required payload file: $path"
        }
    }

    $machines = @{ x64 = 0x8664; arm64 = 0xAA64 }
    $binaries = Get-ChildItem -LiteralPath $Directory -Recurse -File |
        Where-Object Extension -in '.exe', '.dll'
    foreach ($file in $binaries) {
        $machine = Get-PeMachine -File $file
        if ($machine -ne $machines[$Architecture]) {
            throw ('Expected {0} PE machine for {1}, got 0x{2:X4}' -f $Architecture, $file.FullName, $machine)
        }
        Write-Host "Verified $Architecture PE: $($file.Name)"
    }

    # Before packaging we only have the staged payload. On an installed copy,
    # compare the complete file set and hashes with the candidate's inventory.
    if ($PSBoundParameters.ContainsKey('ExpectedFiles')) {
        $actual = @(Get-FreelyPayloadInventory -Directory $Directory)
        $differences = Compare-Object $ExpectedFiles $actual -Property path, sha256 -CaseSensitive
        if ($differences) {
            $differences | Format-Table | Out-String | Write-Host
            throw 'Installed files did not match the packaged inventory'
        }
    }
}

function Get-FreelyPayloadInventory {
    param([Parameter(Mandatory)][string]$Directory)

    Get-ChildItem -LiteralPath $Directory -Recurse -File | Sort-Object FullName | ForEach-Object {
        $entry = [ordered]@{
            path = [IO.Path]::GetRelativePath($Directory, $_.FullName).Replace('\', '/')
            sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        }
        if ($_.Extension -in '.exe', '.dll') { $entry.fileVersion = $_.VersionInfo.FileVersion }
        [PSCustomObject]$entry
    }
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

Export-ModuleMember -Function Assert-FreelyPayload, Get-FreelyPayloadInventory, Get-PeMachine, Find-VisualCppRuntime
