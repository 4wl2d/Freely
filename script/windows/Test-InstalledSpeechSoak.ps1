[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.0.0',
    [Parameter(Mandatory)][string]$PackageDirectory,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedSourceTree,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedProvenanceSha256,
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedSigningCertificateThumbprint,
    [Parameter(Mandatory)][string]$CorpusDirectory,
    [Parameter(Mandatory)][string]$ModelRoot,
    [Parameter(Mandatory)][string]$EvidenceDirectory,
    [switch]$HostedComponent,
    [switch]$HostedAmiFixture,
    [switch]$ShortDiagnostic,
    [ValidateSet(120, 360)][int]$ShortDiagnosticSeconds = 360,
    [switch]$OrtNoIntraSpinning,
    [switch]$OrtCropActualMel,
    [switch]$OrtCropPartialActualMel,
    [switch]$ShortQuality
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($ShortQuality -and (!$HostedAmiFixture -or $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or
    $ShortDiagnostic -or $OrtNoIntraSpinning -or $OrtCropActualMel -or $OrtCropPartialActualMel)) {
    throw 'The five-second ONNX quality run requires its own hosted public AMI fixture mode.'
}
if ($HostedAmiFixture -and (!$HostedComponent -or $ExpectedSigningCertificateThumbprint)) {
    throw 'The public AMI fixture requires the unsigned hosted component lane.'
}
if ($ShortDiagnostic -and !$HostedAmiFixture) {
    throw 'The short diagnostic requires the unsigned hosted public AMI fixture.'
}
if ($ShortDiagnosticSeconds -ne 360 -and !$ShortDiagnostic) {
    throw 'A different replay duration requires the short diagnostic.'
}
if ($OrtNoIntraSpinning -and !$ShortDiagnostic) {
    throw 'Disabling ONNX intra-op spinning is available only for the short diagnostic.'
}
if ($OrtCropActualMel -and (!$ShortDiagnostic -or $OrtNoIntraSpinning)) {
    throw 'ONNX actual mel cropping requires the short diagnostic with default intra-op spinning.'
}
if ($OrtCropPartialActualMel -and (!$ShortDiagnostic -or $OrtNoIntraSpinning -or $OrtCropActualMel)) {
    throw 'Partial-only ONNX mel cropping requires its own short diagnostic with default intra-op spinning.'
}
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
. (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')
. (Join-Path $PSScriptRoot 'ResidentPanelSmoke.ps1')
if ($ShortQuality) { . (Join-Path $PSScriptRoot 'ShortQualityEvidence.ps1') }

function Get-FreelySoakHash {
    param([string]$Path)
    Assert-FreelyFixturePath $Path
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Open-FreelySoakInput {
    param([string]$Path, $Handles)
    Assert-FreelyFixturePath $Path
    $Handles.Add([IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read))
}

function Get-FreelyShortSoakCheck {
    param($Report, [string]$Trace, [int]$HostPid, [int]$WorkerPid,
        [bool]$NoIntraSpinning, [bool]$CropActualMel, [int]$Seconds = 360, [bool]$CropPartialActualMel)

    $samples = @(Get-Content -LiteralPath $Trace | ForEach-Object { $_ | ConvertFrom-Json -AsHashtable })
    $expectedTicks = @(for ($tick = 0; $tick -lt $Seconds; $tick += 5) { $tick })
    $expectedFrames = $Seconds * 50
    $actualTicks = @($samples | ForEach-Object { $_['audio_seconds'] })
    $wrongProcesses = @($samples | Where-Object { $_['host_pid'] -ne $HostPid -or $_['worker_pid'] -ne $WorkerPid })
    $observedSwitch = $Report['onnx_intra_op_spinning_disabled']
    # Older baseline binaries use default spinning and did not report the switch.
    $variantMatches = if ($null -eq $observedSwitch) { !$NoIntraSpinning } else {
        $observedSwitch -is [bool] -and $observedSwitch -eq $NoIntraSpinning
    }
    $observedCrop = $Report['onnx_actual_mel_crop_enabled']
    $cropMatches = if ($Report.Contains('onnx_actual_mel_crop_enabled')) {
        $observedCrop -is [bool] -and $observedCrop -eq $CropActualMel
    } else { !$CropActualMel }
    $observedPartialCrop = $Report['onnx_partial_actual_mel_crop_enabled']
    $partialCropMatches = if ($Report.Contains('onnx_partial_actual_mel_crop_enabled')) {
        $observedPartialCrop -is [bool] -and $observedPartialCrop -eq $CropPartialActualMel
    } else { !$CropPartialActualMel }
    $checks = [ordered]@{
        shortReplay = $Report.phase -ceq 'phase2-headless-soak' -and
            $Report.duration_seconds -eq $Seconds -and $null -eq $Report.release_memory_growth
        completeTrace = ($actualTicks -join ',') -ceq ($expectedTicks -join ',')
        sameProcesses = $wrongProcesses.Count -eq 0
        bothSourcesCompleteWithoutLoss = $Report.expected_frames_per_source -eq $expectedFrames -and
            $Report.local_source.received_frames -eq $expectedFrames -and $Report.remote_source.received_frames -eq $expectedFrames -and
            $Report.local_source.dropped_seconds -eq 0 -and $Report.remote_source.dropped_seconds -eq 0 -and
            $Report.gap_events -eq 0
        variantMatches = $variantMatches -and $cropMatches -and $partialCropMatches
    }
    $reportedFixturePassed = $Report.passed -is [bool] -and $Report.passed
    [ordered]@{
        scope = "$Seconds-second hosted ONNX diagnostic"
        passed = $reportedFixturePassed -and ($checks.Values -notcontains $false)
        reportedFixturePassed = $reportedFixturePassed
        checks = $checks
        hostPids = @($samples | ForEach-Object { $_['host_pid'] } | Sort-Object -Unique)
        workerPids = @($samples | ForEach-Object { $_['worker_pid'] } | Sort-Object -Unique)
        traceSamples = $samples.Count
        requestedNoIntraSpinning = $NoIntraSpinning
        observedNoIntraSpinning = $observedSwitch
        requestedActualMelCrop = $CropActualMel
        observedActualMelCrop = $observedCrop
        requestedPartialActualMelCrop = $CropPartialActualMel
        observedPartialActualMelCrop = $observedPartialCrop
    }
}

function Get-FreelySoakWorker {
    param([Diagnostics.Process]$Replay, [string]$Executable,
        [switch]$NoIntraSpinning, [switch]$CropActualMel, [int]$PinTimeoutMilliseconds = 300000,
        [switch]$CropPartialActualMel)
    $workerFlag = if ($CropPartialActualMel) {
        '--internal-ort-worker-crop-partial-actual-mel'
    } elseif ($CropActualMel) {
        '--internal-ort-worker-crop-actual-mel'
    } elseif ($NoIntraSpinning) {
        '--internal-ort-worker-no-intra-spinning'
    } else { '--internal-ort-worker' }
    $workerPattern = '(?:^|\s)' + [regex]::Escape($workerFlag) + '(?:\s|$)'
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while (!$Replay.HasExited -and $wait.ElapsedMilliseconds -lt $PinTimeoutMilliseconds) {
        $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($Replay.Id)")
        if ($children.Count -gt 1) { throw 'The replay created more than one direct child.' }
        if ($children.Count -eq 1) {
            $child = $children[0]
            if ($child.ExecutablePath -ine $Executable -or
                $child.CommandLine -cnotmatch $workerPattern) {
                throw 'The replay child is not the exact installed ONNX worker.'
            }
            $worker = [Diagnostics.Process]::GetProcessById([int]$child.ProcessId)
            try {
                [void]$worker.Handle
                $pinned = Get-CimInstance Win32_Process -Filter "ProcessId=$($worker.Id)"
                if ($Replay.HasExited -or $worker.HasExited -or !$pinned -or
                    $pinned.ParentProcessId -ne $Replay.Id -or
                    $pinned.CreationDate -ne $child.CreationDate -or
                    $worker.MainModule.FileName -ine $Executable -or
                    $worker.StartTime -lt $Replay.StartTime) {
                    throw 'The exact ONNX worker could not be pinned.'
                }
                return $worker
            }
            catch {
                $worker.Dispose()
                throw
            }
        }
        [void]$Replay.WaitForExit(500)
    }
    throw 'The installed replay did not start a pinnable ONNX worker.'
}

if (!$IsWindows -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine $Architecture) {
    throw 'Use native PowerShell matching the target Windows architecture.'
}
$os = Get-CimInstance Win32_OperatingSystem
if ($HostedComponent) {
    $expectedProduct = if ($Architecture -eq 'x64') { 3 } else { 1 }
    $minimumBuild = if ($Architecture -eq 'x64') { 26100 } else { 26200 }
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
        $os.ProductType -ne $expectedProduct -or [int]$os.BuildNumber -lt $minimumBuild) {
        throw 'Hosted component replay requires the standard native Windows runner for its architecture.'
    }
}
elseif ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26200 -or !$ExpectedSigningCertificateThumbprint) {
    throw 'Signed candidate replay requires Windows 11 25H2 or later and its pinned Authenticode signer.'
}

$directory = (Resolve-Path -LiteralPath $PackageDirectory).Path
$corpus = (Resolve-Path -LiteralPath $CorpusDirectory).Path
$models = (Resolve-Path -LiteralPath $ModelRoot).Path
$parent = (Resolve-Path -LiteralPath $EvidenceDirectory).Path
Assert-FreelyFixturePath $parent
$evidenceName = if ($ShortQuality) { 'short-quality' } else { "windows-soak-$Architecture-$([guid]::NewGuid())" }
$evidence = (New-Item -ItemType Directory -Path (Join-Path $parent $evidenceName)).FullName
$machine = if ($Architecture -eq 'x64') { 0x8664 } else { 0xAA64 }
$rustArch = if ($Architecture -eq 'x64') { 'x86_64' } else { 'aarch64' }
$stem = "Freely-$Version-windows-$Architecture"
$receipt = [ordered]@{
    schemaVersion = 1; status = 'failed'; stage = 'inputs'
    scope = 'paced installed ONNX component replay'
    lane = if ($HostedComponent) { 'githubHostedComponent' } else { 'signedWindowsClientComponent' }
    architecture = $Architecture
    os = @{ caption = $os.Caption; build = [int]$os.BuildNumber; productType = $os.ProductType }
    startedAtUtc = [datetime]::UtcNow.ToString('o')
}
$hardware = [ordered]@{
    visibleMemoryBytes = [long]$os.TotalVisibleMemorySize * 1KB
    effectiveLogicalCpuCount = [Environment]::ProcessorCount
    processorPackages = $null
}
try {
    $hardware.processorPackages = @(Get-CimInstance -ClassName Win32_Processor `
        -Property Name,NumberOfCores,NumberOfLogicalProcessors -OperationTimeoutSec 5 -ErrorAction Stop |
        ForEach-Object {
            @{
                name = ([string]$_.Name).Trim()
                cores = $_.NumberOfCores
                logicalCpus = $_.NumberOfLogicalProcessors
            }
        })
}
catch {
    Write-Warning 'The Windows replay could not observe guest processor topology.'
}
$receipt.guestHardware = $hardware
if ($HostedComponent) {
    $receipt.runnerImage = @{ os = $env:ImageOS; version = $env:ImageVersion }
}
if ($ShortDiagnostic) {
    $receipt.scope = "$ShortDiagnosticSeconds-second paced installed ONNX diagnostic"
    $receipt.lane = 'githubHostedShortDiagnostic'
    $receipt.durationSeconds = $ShortDiagnosticSeconds
    $receipt.ortNoIntraSpinning = [bool]$OrtNoIntraSpinning
    $receipt.ortCropActualMel = [bool]$OrtCropActualMel
    $receipt.ortCropPartialActualMel = [bool]$OrtCropPartialActualMel
}
if ($ShortQuality) {
    $receipt.scope = 'five-second installed ONNX fixed-window quality diagnostic'
    $receipt.lane = 'githubHostedShortQuality'
    $receipt.windowSeconds = 5
}

$handles = [Collections.Generic.List[IO.FileStream]]::new()
$replay = $null
$worker = $null
$stdout = $null
$stderr = $null
$copyOut = $null
$copyErr = $null
try {
    $null = Get-Command uv -ErrorAction Stop
    & uv run --no-project --offline --no-python-downloads python --version
    if ($LASTEXITCODE -ne 0) { throw 'The offline verification interpreter is unavailable.' }
    if (!$ShortDiagnostic -and !$ShortQuality) {
        $verifier = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../Benchmarks/STT/verify_release_soak.py')).Path
        Open-FreelySoakInput $verifier $handles
        $receipt.verifierSha256 = Get-FreelySoakHash $verifier
    }
    $provenancePath = Join-Path $directory "$stem-provenance.json"
    Open-FreelySoakInput $provenancePath $handles
    $receipt.provenanceSha256 = Get-FreelySoakHash $provenancePath
    $provenance = Get-Content -LiteralPath $provenancePath -Raw | ConvertFrom-Json -AsHashtable
    if ($receipt.provenanceSha256 -cne $ExpectedProvenanceSha256 -or
        $provenance.sourceTree -cne $ExpectedSourceTree -or $provenance.sourceRevision -cnotmatch '^[0-9a-f]{40}$' -or
        $provenance.target -cne "$rustArch-pc-windows-msvc" -or
        $provenance.installer.filename -cne "$stem.msi" -or
        $provenance.inventory.filename -cne "$stem-components.json") {
        throw 'Package provenance did not bind the requested source tree and native Windows target.'
    }
    $receipt.sourceRevision = $provenance.sourceRevision
    $receipt.sourceTree = $provenance.sourceTree
    $package = Join-Path $directory "$stem.msi"
    $inventoryPath = Join-Path $directory "$stem-components.json"
    Open-FreelySoakInput $package $handles
    Open-FreelySoakInput $inventoryPath $handles
    $receipt.msiSha256 = Get-FreelySoakHash $package
    $receipt.inventorySha256 = Get-FreelySoakHash $inventoryPath
    if ($receipt.msiSha256 -cne $provenance.installer.sha256 -or
        $receipt.inventorySha256 -cne $provenance.inventory.sha256) {
        throw 'MSI or inventory bytes differed from the pinned provenance.'
    }
    $inventory = Get-Content -LiteralPath $inventoryPath -Raw | ConvertFrom-Json
    if ($inventory.schemaVersion -ne 1 -or $inventory.architecture -cne $Architecture -or
        $inventory.package -cne "$stem.msi") {
        throw 'The inventory does not identify the candidate MSI.'
    }
    $installed = Join-Path $env:ProgramFiles 'Freely'
    $exe = Join-Path $installed 'freely-desktop.exe'
    Assert-FreelyFixturePath $installed
    foreach ($file in (Get-ChildItem -LiteralPath $installed -Recurse -File)) {
        Open-FreelySoakInput $file.FullName $handles
    }
    Assert-FreelyPayload -Directory $installed -Architecture $Architecture
    if (Compare-Object $inventory.files @(Get-FreelyPayloadInventory -Directory $installed) -Property path, sha256) {
        throw 'The installed payload differs from the pinned MSI component inventory.'
    }
    $receipt.executableSha256 = Get-FreelySoakHash $exe
    if ($ExpectedSigningCertificateThumbprint) {
        $receipt.authenticode = @{
            installer = Get-FreelyAuthenticodeEvidence -Path $package -ExpectedThumbprint $ExpectedSigningCertificateThumbprint
            executable = Get-FreelyAuthenticodeEvidence -Path $exe -ExpectedThumbprint $ExpectedSigningCertificateThumbprint
        }
    }

    $fixtures = @(
        @{ name = 'local.f32'; size = 1943104; sha256 = '51a6c52cf4cea06c519ae38cb2d94d4ea1a8fd29c75cc3e359ea5d07f5bd6a9b' }
        @{ name = 'remote.f32'; size = 2183644; sha256 = 'fcb67abcfc9a0772b69a3e3e64458f6d46870491b717f32587f0e51e4de038d6' }
    )
    $fixtureDescription = 'two-source Mac replay fixture'
    if ($ShortQuality) {
        $frozenReceipt = Join-Path $PSScriptRoot '../../Benchmarks/results/onnx-short-quality-ami-en2001a.json'
        $preparedReceipt = Join-Path $corpus 'short-quality-receipt.json'
        $plan = Join-Path $corpus 'short-quality-fixtures.json'
        foreach ($inputFile in @($frozenReceipt, $preparedReceipt, $plan)) { Open-FreelySoakInput $inputFile $handles }
        $frozenText = (Get-Content -LiteralPath $frozenReceipt -Raw).Replace("`r`n", "`n")
        $actualText = Get-Content -LiteralPath $preparedReceipt -Raw
        if ($actualText -cne $frozenText) { throw 'The prepared AMI quality receipt differs from the frozen receipt.' }
        $frozen = ConvertFrom-Json -InputObject $frozenText -AsHashtable
        if ((Get-FreelySoakHash $plan) -cne $frozen.fixturePlanSha256) {
            throw 'The private AMI quality plan differs from the frozen plan hash.'
        }
        $receipt.fixturePlanSha256 = $frozen.fixturePlanSha256
        $receipt.fixtureReceiptSha256 = Get-FreelySoakHash $preparedReceipt
        $receipt.fixtureProfile = 'ami-short-quality-en2001a-v1'
        $fixtures = @(foreach ($name in @('local.f32', 'remote.f32')) {
            @{ name = $name; size = 19200000; sha256 = $frozen.pcmSha256[$name] }
        })
        $fixtureDescription = 'frozen public AMI quality fixture'
    }
    elseif ($HostedAmiFixture) {
        $fixtureManifestPath = Join-Path $PSScriptRoot '../../Benchmarks/STT/hosted-soak-ami-manifest.json'
        Open-FreelySoakInput $fixtureManifestPath $handles
        $fixtureManifest = Get-Content -LiteralPath $fixtureManifestPath -Raw | ConvertFrom-Json -AsHashtable
        if ($fixtureManifest.schemaVersion -ne 1 -or $fixtureManifest.fixtureProfile -cne 'ami-public-300s-v1' -or
            ($fixtureManifest.fixtures.name -join ',') -cne 'local.f32,remote.f32') {
            throw 'Unexpected manifest for the public AMI replay fixture.'
        }
        $fixtures = $fixtureManifest.fixtures
        $fixtureDescription = 'public AMI replay fixture'
        $receipt.fixtureProfile = $fixtureManifest.fixtureProfile
        $receipt.fixtureManifestSha256 = Get-FreelySoakHash $fixtureManifestPath
    }
    $receipt.fixtures = @(foreach ($fixture in $fixtures) {
        $path = Join-Path $corpus $fixture.name
        Open-FreelySoakInput $path $handles
        if ((Get-Item -LiteralPath $path).Length -ne $fixture.size -or
            (Get-FreelySoakHash $path) -cne $fixture.sha256) {
            throw "The staged PCM did not match the pinned $fixtureDescription."
        }
        $fixture
    })
    $receipt.models = @(foreach ($name in @('parakeet-v3-sherpa-onnx-int8.json', 'nemo128-onnx.json')) {
        $manifestPath = Join-Path $installed "Resources/Models/$name"
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        if ($manifest.schemaVersion -ne 1 -or $manifest.id -cnotmatch '^[a-z0-9-]+$' -or
            $manifest.revision -cnotmatch '^[0-9a-f]{40}$' -or !$manifest.files) {
            throw 'The installed speech manifest is not a pinned model.'
        }
        $model = Join-Path $models "$($manifest.id)-$($manifest.revision)"
        foreach ($file in $manifest.files) {
            if ($file.path -cnotmatch '^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$' -or
                $file.sha256 -cnotmatch '^[0-9a-f]{64}$') {
                throw 'The installed model manifest contains an unexpected asset record.'
            }
            $path = Join-Path $model $file.path
            Open-FreelySoakInput $path $handles
            if ((Get-Item -LiteralPath $path).Length -ne $file.size -or
                (Get-FreelySoakHash $path) -cne $file.sha256) {
                throw 'A staged speech asset did not match the installed manifest.'
            }
        }
        @{ id = $manifest.id; revision = $manifest.revision; manifestSha256 = Get-FreelySoakHash $manifestPath }
    })

    $receipt.stage = 'launch'
    $reportPath = if ($ShortQuality) { Join-Path $corpus 'private-native-quality.json' } else { Join-Path $evidence 'result.json' }
    $tracePath = Join-Path $evidence 'result.memory.jsonl'
    $checkedPath = Join-Path $evidence 'verification.json'
    if (!$ShortQuality) {
        $stdout = [IO.File]::Open((Join-Path $evidence 'stdout.log'), [IO.FileMode]::CreateNew)
        $stderr = [IO.File]::Open((Join-Path $evidence 'stderr.log'), [IO.FileMode]::CreateNew)
    }
    $start = [Diagnostics.ProcessStartInfo]::new($exe)
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.WorkingDirectory = if ($ShortQuality) { $corpus } else { $evidence }
    $start.Environment.Clear()
    $start.Environment['SystemRoot'] = $env:SystemRoot
    $start.Environment['PATH'] = "$(Join-Path $env:SystemRoot 'System32');$env:SystemRoot"
    if ($ShortQuality) {
        $receipt.onnxRuntimeSha256 = Get-FreelySoakHash (Join-Path $installed 'onnxruntime.dll')
        $replayArguments = @('--speech-soak', '--quality-pair', '--seconds', '5',
            '--fixture-plan', $plan, '--fixture-plan-sha256', $receipt.fixturePlanSha256,
            '--model-root', $models, '--output', $reportPath,
            '--installed-exe-sha256', $receipt.executableSha256, '--installed-onnx-sha256', $receipt.onnxRuntimeSha256)
    }
    else {
        $replayOptions = if ($ShortDiagnostic) {
            @('--seconds', $ShortDiagnosticSeconds.ToString([Globalization.CultureInfo]::InvariantCulture), '--memory-trace')
        } else { '--release-memory-gate' }
        if ($OrtNoIntraSpinning) { $replayOptions += '--ort-no-intra-spinning' }
        if ($OrtCropActualMel) { $replayOptions += '--ort-crop-actual-mel' }
        if ($OrtCropPartialActualMel) { $replayOptions += '--ort-crop-partial-actual-mel' }
        $replayArguments = @('--speech-soak') + $replayOptions + @(
            '--corpus-dir', $corpus, '--model-root', $models, '--output', $reportPath)
    }
    foreach ($argument in $replayArguments) {
        $start.ArgumentList.Add($argument)
    }
    $replay = [Diagnostics.Process]::Start($start)
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    [void]$replay.Handle
    $receipt.hostPid = $replay.Id
    $receipt.hostStartedAtUtc = $replay.StartTime.ToUniversalTime().ToString('o')
    if ($ShortQuality) {
        $copyOut = $replay.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $copyErr = $replay.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        $receipt.stage = 'quality'
        if (!$replay.WaitForExit(315000)) { throw 'The native ONNX quality pair exceeded its harness deadline.' }
        $receipt.exitCode = $replay.ExitCode
        if (!$copyOut.Wait(5000) -or !$copyErr.Wait(5000)) {
            throw 'The native ONNX quality pair did not close its output streams.'
        }
        $receipt.stage = 'verification'
        Open-FreelySoakInput $reportPath $handles
        if ((Get-Item -LiteralPath $reportPath).Length -gt 64KB) { throw 'The native quality report exceeded its size bound.' }
        try { $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json -AsHashtable }
        catch { throw 'The native quality report was not valid JSON.' }
        try { $aggregate = Get-FreelyQualityAggregate $report $receipt $frozen.profiles $machine }
        catch { throw 'The native ONNX quality report did not match its aggregate schema or pinned inputs.' }
        $published = Join-Path $evidence 'quality-result.json'
        Write-FreelyResidentEvidence $published $aggregate
        $receipt.resultSha256 = Get-FreelySoakHash $published
        $receipt.nativeResultSha256 = Get-FreelySoakHash $reportPath
        if (!$aggregate.complete -or $receipt.exitCode -ne 0) {
            throw 'The installed ONNX quality pair did not complete. See the aggregate report.'
        }
        $receipt.status = 'passed'
        $receipt.stage = 'finished'
        return
    }
    $copyOut = $replay.StandardOutput.BaseStream.CopyToAsync($stdout)
    $copyErr = $replay.StandardError.BaseStream.CopyToAsync($stderr)
    $pinTimeout = if ($ShortDiagnostic -and $ShortDiagnosticSeconds -eq 120) { 120000 } else { 300000 }
    $worker = Get-FreelySoakWorker $replay $exe -NoIntraSpinning:$OrtNoIntraSpinning `
        -CropActualMel:$OrtCropActualMel -CropPartialActualMel:$OrtCropPartialActualMel `
        -PinTimeoutMilliseconds $pinTimeout
    $receipt.workerPid = $worker.Id
    $receipt.workerStartedAtUtc = $worker.StartTime.ToUniversalTime().ToString('o')
    $receipt.stage = 'replay'
    if ($HostedComponent) {
        Write-Host "Pinned native $Architecture ONNX replay host PID $($replay.Id) and worker PID $($worker.Id)."
    }
    $deadlineMinutes = if ($ShortDiagnostic) { 2 + $ShortDiagnosticSeconds / 60 } else { 270 }
    $deadlineMilliseconds = [timespan]::FromMinutes($deadlineMinutes).TotalMilliseconds
    do {
        $remaining = [int][Math]::Max(0, $deadlineMilliseconds - $elapsed.ElapsedMilliseconds)
        $interval = if ($HostedComponent) { [Math]::Min(60000, $remaining) } else { $remaining }
        if ($replay.WaitForExit($interval)) { break }
        if ($remaining -le $interval) {
            if ($ShortDiagnostic) { throw "The short diagnostic exceeded its $deadlineMinutes minute harness deadline." }
            throw 'The installed replay exceeded its 4 hour 30 minute harness deadline.'
        }
        $traceInfo = Get-Item -LiteralPath $tracePath -ErrorAction SilentlyContinue
        $traceBytes = if ($traceInfo -is [IO.FileInfo]) { $traceInfo.Length } else { 0 }
        $replaySeconds = [int][Math]::Floor($elapsed.Elapsed.TotalSeconds)
        Write-Host "ONNX replay elapsedSeconds=$replaySeconds memoryTraceBytes=$traceBytes workerExited=$($worker.HasExited)"
    } while ($true)
    $receipt.exitCode = $replay.ExitCode
    $receipt.workerExited = $worker.WaitForExit(5000)
    if (!$receipt.workerExited) { throw 'The exact ONNX worker remained alive after its replay host exited.' }
    if (!$copyOut.Wait(5000) -or !$copyErr.Wait(5000)) {
        throw 'The installed replay did not close its output streams.'
    }

    $receipt.stage = 'verification'
    Open-FreelySoakInput $reportPath $handles
    Open-FreelySoakInput $tracePath $handles
    if ($ShortDiagnostic) {
        $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json -AsHashtable
        $diagnosticResult = Get-FreelyShortSoakCheck -Report $report -Trace $tracePath `
            -HostPid $replay.Id -WorkerPid $worker.Id -NoIntraSpinning ([bool]$OrtNoIntraSpinning) `
            -CropActualMel ([bool]$OrtCropActualMel) -CropPartialActualMel ([bool]$OrtCropPartialActualMel) `
            -Seconds $ShortDiagnosticSeconds
        $diagnosticResult.reportSha256 = Get-FreelySoakHash $reportPath
        $diagnosticResult.traceSha256 = Get-FreelySoakHash $tracePath
        Write-FreelyResidentEvidence $checkedPath $diagnosticResult
        $receipt.verifierExitCode = if ($diagnosticResult.passed) { 0 } else { 1 }
    }
    else {
        & uv run --no-project --offline --no-python-downloads python $verifier --report $reportPath --trace $tracePath --output $checkedPath
        $receipt.verifierExitCode = $LASTEXITCODE
    }
    Open-FreelySoakInput $checkedPath $handles
    if (!$ShortDiagnostic) {
        $report = Get-Content -LiteralPath $reportPath -Raw | ConvertFrom-Json -AsHashtable
    }
    $checked = Get-Content -LiteralPath $checkedPath -Raw | ConvertFrom-Json -AsHashtable
    $native = $report.windows_native_architecture
    if ($report.backend -cne 'onnx-process-int8-tdt-v3' -or $native.rust_target_arch -cne $rustArch -or
        $native.host.process_machine -ne $machine -or $native.host.native_machine -ne $machine -or
        $native.worker.process_machine -ne $machine -or $native.worker.native_machine -ne $machine -or
        @($checked.hostPids).Count -ne 1 -or $checked.hostPids[0] -ne $replay.Id -or
        @($checked.workerPids).Count -ne 1 -or $checked.workerPids[0] -ne $worker.Id -or
        (Compare-Object $receipt.models $report.model_manifests -Property id, revision)) {
        throw 'The report did not match the exact installed native host, worker and model revisions.'
    }
    $receipt.resultSha256 = Get-FreelySoakHash $reportPath
    $receipt.traceSha256 = Get-FreelySoakHash $tracePath
    $receipt.verificationSha256 = Get-FreelySoakHash $checkedPath
    if ($receipt.resultSha256 -cne $checked.reportSha256 -or $receipt.traceSha256 -cne $checked.traceSha256 -or
        $receipt.exitCode -ne 0 -or $receipt.verifierExitCode -ne 0 -or
        $checked.passed -cne $true -or $checked.reportedFixturePassed -cne $true) {
        if ($ShortDiagnostic) { throw 'The installed fixture or short diagnostic checks failed.' }
        throw 'The installed fixture or independent release-soak gates failed.'
    }
    $receipt.status = 'passed'
    $receipt.stage = 'finished'
}
finally {
    try {
        if ($replay -and !$replay.HasExited) {
            $replay.Kill()
            if (!$replay.WaitForExit(5000)) { throw 'The exact replay host did not acknowledge harness cleanup.' }
        }
        if ($worker -and !$worker.HasExited) {
            $receipt.workerExited = $worker.WaitForExit(5000)
        }
        if ($copyOut) { [void]$copyOut.Wait(5000) }
        if ($copyErr) { [void]$copyErr.Wait(5000) }
    }
    finally {
        if ($worker) { $worker.Dispose() }
        if ($replay) { $replay.Dispose() }
        if ($stdout) { $stdout.Dispose() }
        if ($stderr) { $stderr.Dispose() }
        foreach ($handle in $handles) { $handle.Dispose() }
        $receipt.finishedAtUtc = [datetime]::UtcNow.ToString('o')
        Write-FreelyResidentEvidence (Join-Path $evidence 'run.json') $receipt
        Write-Host "Installed speech soak evidence: $evidence"
    }
}
