[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][string]$WorkDirectory,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedSourceTree,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedProvenanceSha256,
    [switch]$ShortDiagnostic,
    [switch]$OrtNoIntraSpinning,
    [switch]$OrtCropActualMel,
    [switch]$OrtCropPair,
    [switch]$OrtCropPartialActualMel,
    [switch]$ShortQuality
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($ShortQuality -and ($ShortDiagnostic -or $OrtNoIntraSpinning -or $OrtCropActualMel -or
    $OrtCropPartialActualMel -or $OrtCropPair)) {
    throw 'The five-second ONNX quality run requires its own hosted replay mode.'
}
if ($OrtNoIntraSpinning -and !$ShortDiagnostic) {
    throw 'Disabling ONNX intra-op spinning is available only for the short diagnostic.'
}
if ($OrtCropActualMel -and (!$ShortDiagnostic -or $OrtNoIntraSpinning)) {
    throw 'ONNX actual mel cropping requires the short diagnostic with default intra-op spinning.'
}
if ($OrtCropPartialActualMel -and (!$ShortDiagnostic -or $OrtNoIntraSpinning -or $OrtCropActualMel -or $OrtCropPair)) {
    throw 'Partial-only ONNX mel cropping requires its own short diagnostic with default intra-op spinning.'
}
if ($OrtCropPair -and (!$ShortDiagnostic -or $OrtNoIntraSpinning -or $OrtCropActualMel)) {
    throw 'The ONNX crop pair requires the short diagnostic and neither single-variant switch.'
}
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine $Architecture) {
    throw 'Use a manually selected standard native Windows GitHub-hosted runner.'
}
$os = Get-CimInstance Win32_OperatingSystem
$productType = if ($Architecture -eq 'x64') { 3 } else { 1 }
$minimumBuild = if ($Architecture -eq 'x64') { 26100 } else { 26200 }
if ($os.ProductType -ne $productType -or [int]$os.BuildNumber -lt $minimumBuild) {
    throw 'The standard hosted runner does not match the native component lane.'
}

. (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')
$work = (Resolve-Path -LiteralPath $WorkDirectory).Path
Assert-FreelyFixturePath $work
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$benchmark = Join-Path $root 'Benchmarks/STT'
$speechManifests = Join-Path $root 'crates/freely-platform-win/models'
$packageDir = Join-Path $work 'package'
$evidence = Join-Path $work 'evidence'
$modelRoot = Join-Path $work 'models'
$amiCache = Join-Path $work 'ami-cache'
$corpus = Join-Path $work 'corpus'
$installed = Join-Path $env:ProgramFiles 'Freely'
$target = if ($Architecture -eq 'x64') { 'x86_64-pc-windows-msvc' } else { 'aarch64-pc-windows-msvc' }
$stem = "Freely-1.0.0-windows-$Architecture"
$msi = Join-Path $packageDir "$stem.msi"
$inventory = Join-Path $packageDir "$stem-components.json"
$provenance = Join-Path $packageDir "$stem-provenance.json"
$logDirectory = if ($ShortQuality) { $work } else { $evidence }

function Invoke-SoakPython {
    param([string[]]$PythonArguments)

    & uv run --no-project --offline --no-python-downloads python @PythonArguments
    if ($LASTEXITCODE -ne 0) { throw "The hosted replay preparation command failed with exit code $LASTEXITCODE." }
}

function Invoke-SoakMsi {
    param([ValidateSet('/i', '/x')][string]$Operation, [string]$Log)

    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $env:SystemRoot 'System32/msiexec.exe'))
    $start.UseShellExecute = $false
    foreach ($argument in @($Operation, $msi, '/qn', '/norestart', '/L*V', $Log)) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (!$process.WaitForExit(180000)) {
            if (!$process.HasExited) { $process.Kill(); [void]$process.WaitForExit(5000) }
            throw "MSI operation $Operation timed out. See $Log."
        }
        if ($process.ExitCode -ne 0) { throw "MSI operation $Operation exited with $($process.ExitCode). See $Log." }
    }
    finally { $process.Dispose() }
}

function Assert-SoakReplayExited {
    param([string]$Executable)

    $active = @(Get-CimInstance Win32_Process -Filter "Name='freely-desktop.exe'" -OperationTimeoutSec 10 |
        Where-Object { !$_.ExecutablePath -or $_.ExecutablePath -ieq $Executable })
    if ($active.Count -ne 0) {
        throw 'Could not verify that the installed replay and worker exited on the shared guest.'
    }
}

function Invoke-SoakCropPair {
    param([string]$ReplayScript, [hashtable]$ReplayArgs, [string]$Executable)

    $evidence = $ReplayArgs.EvidenceDirectory
    $summaryPath = Join-Path $evidence 'onnx-crop-pair.json'
    if (Test-Path -LiteralPath $summaryPath) { throw 'The paired ONNX evidence already exists.' }
    $pair = [ordered]@{
        schemaVersion = 1; status = 'failed'
        scope = 'same-guest installed ONNX default and crop diagnostic'
        durationSeconds = 120
        expectedFramesPerSource = 6000
        transcriptQuality = 'not-scored'
        architecture = $ReplayArgs.Architecture
        sourceTree = $ReplayArgs.ExpectedSourceTree
        provenanceSha256 = $ReplayArgs.ExpectedProvenanceSha256
        attempts = [Collections.Generic.List[object]]::new()
    }
    try {
        Assert-SoakReplayExited $Executable
        foreach ($variant in @('default', 'crop')) {
            $folder = "crop-pair-$variant"
            $attemptArgs = $ReplayArgs.Clone()
            $attemptArgs.EvidenceDirectory = (New-Item -ItemType Directory -Path (Join-Path $evidence $folder)).FullName
            $attempt = [ordered]@{ variant = $variant; status = 'failed'; cleanupVerified = $false }
            $pair.attempts.Add($attempt)
            try {
                & $ReplayScript @attemptArgs -ShortDiagnostic -ShortDiagnosticSeconds 120 -OrtCropActualMel:($variant -eq 'crop')
                $attempt.status = 'passed'
            }
            catch {
                $attempt.error = $_.Exception.Message
                Write-Warning "ONNX $variant replay failed. $($attempt.error)"
            }
            $runs = @(Get-ChildItem -LiteralPath $attemptArgs.EvidenceDirectory -Directory -Filter 'windows-soak-*')
            if ($runs.Count -eq 1 -and (Test-Path -LiteralPath (Join-Path $runs[0].FullName 'run.json'))) {
                $attempt.receipt = "$folder/$($runs[0].Name)/run.json"
            }
            Assert-SoakReplayExited $Executable
            $attempt.cleanupVerified = $true
        }
        if ($pair.attempts.status -contains 'failed') { throw 'One or both ONNX crop pair replays failed.' }
        $pair.status = 'passed'
    }
    finally {
        $pair | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $summaryPath -Encoding utf8NoBOM
    }
}

$inputs = [Collections.Generic.List[IO.FileStream]]::new()
$installedByJob = $false
$soakFailed = $false
try {
    foreach ($path in @($provenance, $msi, $inventory)) {
        Assert-FreelyFixturePath $path
        $inputs.Add([IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read))
    }
    if ((Get-FreelyFixtureHash $provenance) -cne $ExpectedProvenanceSha256) {
        throw 'Package provenance SHA-256 did not match the independently supplied digest.'
    }
    $candidate = Get-Content -LiteralPath $provenance -Raw | ConvertFrom-Json -AsHashtable
    if ($candidate.sourceTree -cne $ExpectedSourceTree -or $candidate.sourceRevision -cnotmatch '^[0-9a-f]{40}$' -or
        $candidate.target -cne $target -or $candidate.installer.filename -cne "$stem.msi" -or
        $candidate.inventory.filename -cne "$stem-components.json" -or
        (Get-FreelyFixtureHash $msi) -cne $candidate.installer.sha256 -or
        (Get-FreelyFixtureHash $inventory) -cne $candidate.inventory.sha256) {
        throw 'The MSI and component inventory do not match the pinned provenance and dispatch tree.'
    }
    $components = Get-Content -LiteralPath $inventory -Raw | ConvertFrom-Json -AsHashtable
    if ($components.schemaVersion -ne 1 -or $components.architecture -cne $Architecture -or
        $components.package -cne "$stem.msi") {
        throw 'The component inventory does not identify the selected hosted MSI.'
    }
    if (Test-Path -LiteralPath $installed) {
        throw 'The disposable runner must start without an installed Freely payload.'
    }

    Invoke-SoakPython @('-c', 'import sys; sys.exit(sys.version_info < (3, 11))')
    $fetch = Join-Path $benchmark 'fetch_verified_model.py'
    $manifestNames = @('parakeet-v3-sherpa-onnx-int8.json', 'nemo128-onnx.json')
    foreach ($name in $manifestNames) {
        $path = Join-Path $speechManifests $name
        $model = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -AsHashtable
        if ($model.id -cnotmatch '^[a-z0-9-]+$' -or $model.revision -cnotmatch '^[0-9a-f]{40}$') {
            throw 'The committed ONNX model is not pinned.'
        }
        Invoke-SoakPython @($fetch, '--manifest', $path, '--output', (Join-Path $modelRoot "$($model.id)-$($model.revision)"))
    }

    $wavManifest = Join-Path $work 'ami-downloads.json'
    if ($ShortQuality) {
        $dual = Get-Content -LiteralPath (Join-Path $benchmark 'dual-corpus-manifest.json') -Raw | ConvertFrom-Json -AsHashtable
        $references = Get-Content -LiteralPath (Join-Path $benchmark 'corpus-manifest.json') -Raw | ConvertFrom-Json -AsHashtable
        $annotation = @($references.sources | Where-Object { $_.file -ceq 'ami_public_manual_1.6.2.zip' })
        $headsets = @(0..4 | ForEach-Object { "EN2001a.Headset-$_.wav" })
        if (($dual.sources.file -join ',') -cne ($headsets -join ',') -or $annotation.Count -ne 1) {
            throw 'The quality fixture must identify the five pinned headsets and original annotation archive.'
        }
        $recordings = @($dual.sources) + $annotation
    }
    else {
        $ami = Get-Content -LiteralPath (Join-Path $benchmark 'release-ami-manifest.json') -Raw | ConvertFrom-Json -AsHashtable
        $hosted = Get-Content -LiteralPath (Join-Path $benchmark 'hosted-soak-ami-manifest.json') -Raw | ConvertFrom-Json -AsHashtable
        $recordings = @(foreach ($fixture in $hosted.fixtures) {
            $recording = @($ami.recordings | Where-Object { $_.meeting -ceq $fixture.meeting })
            if ($recording.Count -ne 1) { throw 'AMI fixture does not identify one pinned recording.' }
            $recording[0]
        })
    }
    @{
        revision = if ($ShortQuality) { 'ami-short-quality-en2001a-v1' } else { $hosted.fixtureProfile }
        files = @($recordings | ForEach-Object { @{ path = $_.file; url = $_.url; size = $_.bytes; sha256 = $_.sha256 } })
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $wavManifest -Encoding utf8NoBOM
    Invoke-SoakPython @($fetch, '--manifest', $wavManifest, '--output', $amiCache)
    if ($ShortQuality) {
        Invoke-SoakPython @((Join-Path $benchmark 'product_ami.py'), 'prepare-short-quality',
            '--from-original-ami', '--cache', $amiCache, '--output', $corpus)
    }
    else {
        Invoke-SoakPython @((Join-Path $benchmark 'product_ami.py'), 'prepare-hosted-soak', '--cache', $amiCache, '--output', $corpus)
        Copy-Item -LiteralPath (Join-Path $corpus 'prepared.json') -Destination (Join-Path $evidence 'ami-attribution.json')
    }

    Invoke-SoakMsi '/i' (Join-Path $logDirectory 'msi-install.log')
    $installedByJob = $true
    foreach ($name in $manifestNames) {
        $committed = Get-FreelyFixtureHash (Join-Path $speechManifests $name)
        $packaged = Get-FreelyFixtureHash (Join-Path $installed "Resources/Models/$name")
        if ($committed -cne $packaged) { throw 'Installed model manifest differs from the reviewed source.' }
    }
    $replayScript = Join-Path $PSScriptRoot 'Test-InstalledSpeechSoak.ps1'
    $replayArgs = @{
        Architecture = $Architecture
        PackageDirectory = $packageDir
        ExpectedSourceTree = $ExpectedSourceTree
        ExpectedProvenanceSha256 = $ExpectedProvenanceSha256
        CorpusDirectory = $corpus
        ModelRoot = $modelRoot
        EvidenceDirectory = $evidence
        HostedComponent = $true
        HostedAmiFixture = $true
    }
    if ($OrtCropPair) {
        Invoke-SoakCropPair $replayScript $replayArgs (Join-Path $installed 'freely-desktop.exe')
    }
    else {
        if ($ShortQuality) { Assert-SoakReplayExited (Join-Path $installed 'freely-desktop.exe') }
        & $replayScript @replayArgs -ShortDiagnostic:$ShortDiagnostic `
            -OrtNoIntraSpinning:$OrtNoIntraSpinning -OrtCropActualMel:$OrtCropActualMel `
            -OrtCropPartialActualMel:$OrtCropPartialActualMel -ShortQuality:$ShortQuality
    }
}
catch {
    $soakFailed = $true
    throw
}
finally {
    try {
        if ($installedByJob) {
            if ($ShortQuality) { Assert-SoakReplayExited (Join-Path $installed 'freely-desktop.exe') }
            Invoke-SoakMsi '/x' (Join-Path $logDirectory 'msi-uninstall.log')
        }
    }
    catch {
        if (!$soakFailed) { throw }
        Write-Warning "The hosted MSI also failed to uninstall. $($_.Exception.Message)"
    }
    finally {
        foreach ($handle in $inputs) { $handle.Dispose() }
    }
}
