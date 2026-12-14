Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1') -Scope Local

function Get-FreelyShaderCompiler {
    param(
        [Parameter(Mandatory)][string]$SdkBin,
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
        [switch]$Optional
    )

    # FXC emits architecture-independent bytecode. Some ARM64 SDKs ship only
    # the x64 tool, regardless of which rc.exe and mt.exe are available.
    $fxc = Join-Path $SdkBin "$Architecture/fxc.exe"
    if ($Architecture -eq 'arm64' -and !(Test-Path -LiteralPath $fxc -PathType Leaf)) {
        $fxc = Join-Path $SdkBin 'x64/fxc.exe'
    }
    if (!(Test-Path -LiteralPath $fxc -PathType Leaf)) {
        if ($Optional) { return }
        throw "The pinned Windows SDK is missing fxc.exe for GPUI shaders in $SdkBin."
    }
    (Get-Item -LiteralPath $fxc).FullName
}

function Read-FreelyBuildMessages {
    param([Parameter(Mandatory, ValueFromPipeline)][string]$Line)

    begin {
        $outputs = [ordered]@{ Whisper = @(); Shaders = @(); Executables = @() }
    }
    process {
        $event = ConvertFrom-Json -InputObject $Line -AsHashtable
        switch ($event['reason']) {
            'compiler-message' {
                # Cargo JSON sends rustc diagnostics down stdout. Keep them visible
                # in the job log and the signed build transcript as they arrive.
                $message = $event['message']
                if ($message['rendered']) { Write-Host $message['rendered'] }
                else { Write-Host $message['message'] }
            }
            'build-script-executed' {
                if ($event['package_id'] -match '#whisper-rs-sys@0\.15\.0$') {
                    $outputs.Whisper += $event['out_dir']
                }
                if ($event['package_id'] -match '#gpui@') {
                    $shader = Join-Path $event['out_dir'] 'shaders_bytes.rs'
                    if ((Test-Path -LiteralPath $shader -PathType Leaf) -and (Get-Item -LiteralPath $shader).Length -gt 0) {
                        $outputs.Shaders += $shader
                    }
                }
            }
            'compiler-artifact' {
                if ($event['target']['name'] -eq 'freely-desktop' -and
                    $event['target']['kind'] -contains 'bin' -and $event['executable']) {
                    $outputs.Executables += $event['executable']
                }
            }
        }
    }
    end { [PSCustomObject]$outputs }
}

function Invoke-FreelyDesktopRelease {
    param(
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
        [string]$ReleaseDirectory = 'target/release',
        [string]$Cargo = 'cargo',
        [string[]]$CargoOptions = @('--locked', '--features', 'freely-desktop/whisper-local'),
        [string]$EvidenceDirectory
    )

    # Inspect only this invocation. A reused target directory may contain
    # generated files for another architecture, compiler or dependency version.
    $build = @('build', '--release', '-p', 'freely-desktop', '--bin', 'freely-desktop',
        '--message-format=json') + $CargoOptions
    if ($EvidenceDirectory) {
        $outputs = & $Cargo @build | Tee-Object -FilePath (Join-Path $EvidenceDirectory 'release-cargo.jsonl') |
            Read-FreelyBuildMessages
    }
    else {
        $outputs = & $Cargo @build | Read-FreelyBuildMessages
    }
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed with exit code $LASTEXITCODE." }
    if (!$outputs -or $outputs.Whisper.Count -ne 1) {
        throw 'Expected one current release build directory for Whisper bindings.'
    }
    if ($outputs.Shaders.Count -ne 1) { throw 'Expected one current release file with embedded GPUI shader bytes.' }
    $expectedExe = Join-Path (Resolve-Path -LiteralPath $ReleaseDirectory).Path 'freely-desktop.exe'
    if ($outputs.Executables.Count -ne 1 -or [IO.Path]::GetFullPath($outputs.Executables[0]) -ine $expectedExe -or
        !(Test-Path -LiteralPath $expectedExe -PathType Leaf)) {
        throw 'Cargo did not produce the expected native Release executable.'
    }
    $machine = if ($Architecture -eq 'arm64') { 0xAA64 } else { 0x8664 }
    if ((Get-PeMachine -File (Get-Item -LiteralPath $expectedExe)) -ne $machine) {
        throw "The Release executable is not native $Architecture."
    }
    & (Join-Path $PSScriptRoot 'Assert-WhisperBindings.ps1') -OutputDirectory $outputs.Whisper[0]
    Write-Host "Embedded shader bindings: $($outputs.Shaders[0])"
    if ($EvidenceDirectory) {
        Copy-Item -LiteralPath (Join-Path $outputs.Whisper[0] 'bindings.rs') -Destination (Join-Path $EvidenceDirectory 'whisper-bindings.rs')
        Copy-Item -LiteralPath $outputs.Shaders[0] -Destination (Join-Path $EvidenceDirectory 'gpui-shaders_bytes.rs')
    }
}

function New-FreelyTextSizeProbe {
    param([Parameter(Mandatory)][string]$OutputDirectory)

    # Both the required compile check and the opt-in interactive test use
    # the native ARM64 SDK environment. This command never runs the probe.
    $source = Join-Path $PSScriptRoot 'HostedTextSizeDiscovery.cpp'
    $probe = Join-Path (Resolve-Path -LiteralPath $OutputDirectory).Path 'HostedTextSizeDiscovery.exe'
    Push-Location -LiteralPath $OutputDirectory
    try {
        & cl.exe /nologo /std:c++17 /EHsc /utf-8 /W4 /WX /MT "/Fe:$probe" $source `
            ole32.lib oleaut32.lib shell32.lib user32.lib runtimeobject.lib | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'Could not build the hosted Text size probe.' }
    }
    finally { Pop-Location }
    if ((Get-PeMachine -File (Get-Item -LiteralPath $probe)) -ne 0xAA64) {
        throw 'Expected a native ARM64 Text size probe.'
    }
    $probe
}

Export-ModuleMember -Function Get-FreelyShaderCompiler, Read-FreelyBuildMessages, Invoke-FreelyDesktopRelease, New-FreelyTextSizeProbe
