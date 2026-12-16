[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][string]$FixtureExecutable,
    [Parameter(Mandatory)][string]$OutputDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
    throw 'Synthetic surface capture requires an explicit GitHub-hosted Windows runner.'
}

Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
. (Join-Path $PSScriptRoot 'ResidentPanelSmoke.ps1')
if (!('Freely.InstalledTests.ResidentSmokeJob' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'ResidentSmokeJob.cs')
}
Initialize-FreelyHostedScreenshotReader

$fixture = Get-Item -LiteralPath $FixtureExecutable
$machine = @{ x64 = 0x8664; arm64 = 0xAA64 }
if ($fixture -isnot [IO.FileInfo] -or ($fixture.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    (Get-PeMachine -File $fixture) -ne $machine[$Architecture] -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ine $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString() -ine $Architecture) {
    throw 'The expected native Freely test executable is unavailable.'
}
$fixtureHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $fixture.FullName).Hash.ToLowerInvariant()
$repo = Join-Path $PSScriptRoot '../..'
$revision = git -C $repo rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $revision -cnotmatch '^[0-9a-f]{40}$') { throw 'The source revision is unavailable.' }
$tree = git -C $repo rev-parse 'HEAD^{tree}'
if ($LASTEXITCODE -ne 0 -or $tree -cnotmatch '^[0-9a-f]{40}$') { throw 'The source tree is unavailable.' }
$output = (New-Item -ItemType Directory -Path $OutputDirectory).FullName

function Assert-FreelyFixtureIdentity {
    param($Job, [Diagnostics.Process]$Process, [string]$Executable, [IntPtr]$Window, [string]$Title)

    $Process.Refresh()
    $ids = @($Job.ProcessIds())
    if ($Process.HasExited -or $ids.Count -ne 1 -or $ids[0] -ne $Process.Id -or
        $Process.MainModule.FileName -ine $Executable -or $Process.MainWindowHandle -ne $Window -or
        $Process.MainWindowTitle -cne $Title) {
        throw 'The fixture lost its exact owned window.'
    }
}

function Wait-FreelyFixtureWindow {
    param($Job, [Diagnostics.Process]$Process, [string]$Executable, [string]$Title)

    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$Process.HasExited -and $timer.Elapsed.TotalSeconds -lt 20) {
        $Process.Refresh()
        $window = $Process.MainWindowHandle
        if ($window -ne [IntPtr]::Zero -and $Process.MainWindowTitle -ceq $Title) {
            Assert-FreelyFixtureIdentity $Job $Process $Executable $window $Title
            return $window
        }
        Start-Sleep -Milliseconds 100
    }
    if ($Process.HasExited) { throw "The fixture exited before opening its window (code $($Process.ExitCode))." }
    throw 'The fixture did not show its exact owned window in time.'
}

$failed = @()
foreach ($surface in @(
    'meeting', 'answer', 'connection-error', 'presentation',
    'guide-welcome', 'guide-audio', 'guide-speech', 'guide-answers', 'guide-ready'
)) {
    $report = Join-Path $output "$surface.json"
    $receipt = [ordered]@{
        schemaVersion = 1
        status = 'failed'
        stage = 'start'
        surface = $surface
        source = 'syntheticProductRenderer'
        method = 'printWindowClient'
        architecture = $Architecture
        gitRevision = $revision
        gitTree = $tree
        fixtureSha256 = $fixtureHash
    }
    try {
        $job = [Freely.InstalledTests.ResidentSmokeJob]::new()
        $process = $null
        try {
            $previousSurface = $env:FREELY_HOSTED_SURFACE
            try {
                $env:FREELY_HOSTED_SURFACE = $surface
                $process = $job.StartHostedSurface($fixture.FullName, $output)
            }
            finally {
                $env:FREELY_HOSTED_SURFACE = $previousSurface
            }

            $receipt.fixturePid = $process.Id
            $receipt.stage = 'waitWindow'
            $title = if ($surface -ceq 'presentation') { 'Freely Presentation' } else { "Freely visual fixture · $surface" }
            $window = Wait-FreelyFixtureWindow $job $process $fixture.FullName $title
            $receipt.stage = 'captureWindow'
            $frame = [Freely.InstalledTests.HostedSetupScreenshot]::Capture($process, $window)
            Assert-FreelyFixtureIdentity $job $process $fixture.FullName $window $title

            $receipt.stage = 'closeWindow'
            [Freely.InstalledTests.HostedSetupScreenshot]::PostClose($process, $window)
            if (!$process.WaitForExit(15000)) { throw 'The fixture window did not close in time.' }
            $receipt.fixtureExitCode = $process.ExitCode
            if ($process.ExitCode -ne 0) { throw "The fixture exited with $($process.ExitCode) after Close." }
            $timer = [Diagnostics.Stopwatch]::StartNew()
            while ($job.ProcessIds().Length -ne 0 -and $timer.ElapsedMilliseconds -lt 2000) {
                Start-Sleep -Milliseconds 20
            }
            $receipt.remainingJobPids = @($job.ProcessIds())
            if ($receipt.remainingJobPids.Count -ne 0) { throw 'The fixture Job did not empty after Close.' }
        }
        finally {
            try { $job.Stop() }
            finally {
                $job.Dispose()
                if ($process) { $process.Dispose() }
            }
        }

        $receipt.stage = 'publish'
        $png = Join-Path $output "$surface.png"
        $staged = "$png.$([guid]::NewGuid()).tmp"
        $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($frame.Png)).ToLowerInvariant()
        try {
            [IO.File]::WriteAllBytes($staged, $frame.Png)
            [IO.File]::Move($staged, $png)
        }
        finally {
            [IO.File]::Delete($staged)
        }
        $receipt.artifact = Split-Path -Leaf $png
        $receipt.width = $frame.Width
        $receipt.height = $frame.Height
        $receipt.sha256 = $hash
        $receipt.stage = 'finished'
        $receipt.status = 'captured'
    }
    catch {
        $receipt.errorType = $_.Exception.GetBaseException().GetType().Name
        $failed += $surface
        Write-Warning "Freely fixture $surface failed at $($receipt.stage). $($_.Exception.Message)"
    }
    finally {
        Write-FreelyResidentEvidence $report $receipt
    }
}
if ($failed.Count) { throw "Freely synthetic surface capture failed for $($failed -join ', ')." }
