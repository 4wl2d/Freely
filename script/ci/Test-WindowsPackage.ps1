# Exercise the real source checks with local PR metadata and no external writes.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'SpeechReplayOptions.psm1')

# Of 64 combinations only soak, quality, diagnostic and its four variations work.
$flags = @('SHORT_DIAGNOSTIC', 'SHORT_QUALITY', 'ORT_NO_INTRA_SPINNING',
           'ORT_CROP_ACTUAL_MEL', 'ORT_CROP_PARTIAL_ACTUAL_MEL', 'ORT_CROP_PAIR')
$testEnvironment = $flags + @('RUNNER_TEMP', 'GITHUB_SHA', 'GITHUB_WORKSPACE',
    'GITHUB_ENV', 'GITHUB_OUTPUT', 'SOURCE_RUN_ID', 'PACKAGE_ARTIFACT', 'EXPECTED_PROVENANCE_SHA256')
$original = @{}
foreach ($key in $testEnvironment) {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}

$root = (New-TemporaryFile).FullName
Remove-Item -LiteralPath $root
New-Item -ItemType Directory -Path $root | Out-Null
try {
    foreach ($mask in 0..63) {
        for ($i = 0; $i -lt $flags.Count; $i++) {
            $value = if ($mask -band (1 -shl $i)) { 'true' } else { 'false' }
            [Environment]::SetEnvironmentVariable($flags[$i], $value)
        }
        $switches = Get-SpeechReplayOptions
        $valid = $true
        try { Assert-SpeechReplayOptions @switches } catch { $valid = $false }
        if ($valid -ne ($mask -in @(0, 1, 2, 5, 9, 17, 33))) {
            throw "Unexpected ONNX option validation for mask $mask."
        }
    }
    foreach ($key in $flags) { [Environment]::SetEnvironmentVariable($key, 'false') }

    $env:RUNNER_TEMP = $root
    $env:GITHUB_WORKSPACE = $root
    $env:GITHUB_ENV = Join-Path $root 'job.env'
    $env:GITHUB_OUTPUT = Join-Path $root 'job.output'
    $env:GITHUB_SHA = git rev-parse HEAD
    $tree = git rev-parse 'HEAD^{tree}'
    $env:SOURCE_RUN_ID = '17'
    $env:PACKAGE_ARTIFACT = 'freely-hosted-package-windows-11-arm'
    $env:EXPECTED_PROVENANCE_SHA256 = 'C' * 64
    $metadata = @{
        id = 17; run_attempt = 2; path = '.github/workflows/rust.yml'; event = 'pull_request'
        status = 'completed'; conclusion = 'success'; head_sha = $env:GITHUB_SHA
    }
    function gh {
        if ($args[0] -eq 'api') { return ($metadata | ConvertTo-Json -Compress) }
        if ($args[0] -ne 'run' -or $args[1] -ne 'download' -or $args[2] -ne '17' -or
            $args[6] -ne $env:PACKAGE_ARTIFACT) { throw 'Unexpected artifact download.' }
        Set-Content -LiteralPath (Join-Path $args[-1] 'downloaded') -Value $args[6]
    }

    $fetch = Join-Path $PSScriptRoot 'Get-WindowsPackage.ps1'
    foreach ($bad in @{ head_sha = '0' * 40; status = 'queued'; conclusion = 'failure'
                        event = 'push'; path = 'another.yml'; id = 18 }.GetEnumerator()) {
        $old = $metadata[$bad.Key]
        $metadata[$bad.Key] = $bad.Value
        try {
            & $fetch -Purpose Speech
            throw "Accepted wrong $($bad.Key)."
        } catch {
            if ($_.Exception.Message -notlike 'The source must be*') { throw }
        }
        $metadata[$bad.Key] = $old
    }
    & $fetch -Purpose TextSize
    $env:PACKAGE_ARTIFACT = 'freely-hosted-package-windows-2025'
    & $fetch -Purpose Speech
    foreach ($file in 'dist/install-smoke/live-text-size-source.json', 'freely-hosted-onnx/evidence/source-run.json') {
        $receipt = Get-Content -Raw -LiteralPath (Join-Path $root $file) | ConvertFrom-Json
        if ($receipt.runAttempt -ne 2 -or $receipt.expectedSourceTree -cne $tree -or
            $receipt.expectedProvenanceSha256 -cne ('c' * 64) -or $receipt.headSha -cne $env:GITHUB_SHA) {
            throw "Invalid source receipt in $file."
        }
    }
    if ((Get-Content -LiteralPath $env:GITHUB_OUTPUT) -cne "tree=$tree" -or
        (Get-Content -LiteralPath $env:GITHUB_ENV) -cnotcontains "FREELY_HOSTED_TEXT_SIZE_SOURCE_TREE=$tree") {
        throw 'Manual jobs must receive the checked source tree.'
    }
    Write-Host 'Checked 64 replay modes, six source mismatches and both artifact consumers.'
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
    Remove-Item -LiteralPath $root -Recurse -Force
}
