# Bind manual QA to the exact PR build. The installed check independently
# verifies the package bytes against the supplied provenance and source tree.
[CmdletBinding()]
param([Parameter(Mandatory)][ValidateSet('TextSize', 'Speech')][string]$Purpose)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($Purpose -eq 'Speech') {
    Import-Module (Join-Path $PSScriptRoot 'SpeechReplayOptions.psm1')
    $options = Get-SpeechReplayOptions
    Assert-SpeechReplayOptions @options
}

$runId = $env:SOURCE_RUN_ID
$artifact = $env:PACKAGE_ARTIFACT
if ($runId -cnotmatch '^[1-9][0-9]*$' -or $env:EXPECTED_PROVENANCE_SHA256 -notmatch '^[0-9a-f]{64}$') {
    throw 'Supply a successful PR run ID and the expected provenance digest for this architecture.'
}
if ($artifact -cnotin @('freely-hosted-package-windows-11-arm', 'freely-hosted-package-windows-2025') -or
    ($Purpose -eq 'TextSize' -and $artifact -cne 'freely-hosted-package-windows-11-arm')) {
    throw 'Unexpected Windows package for the requested check.'
}
$head = git rev-parse --verify 'HEAD^{commit}'
if ($LASTEXITCODE -ne 0 -or $head -cne $env:GITHUB_SHA) {
    throw 'The dispatch checkout does not match GITHUB_SHA.'
}
$tree = git rev-parse --verify 'HEAD^{tree}'
if ($LASTEXITCODE -ne 0 -or $tree -cnotmatch '^[0-9a-f]{40}$') {
    throw 'Could not identify the dispatch Git tree.'
}
$runJson = gh api "repos/$env:GITHUB_REPOSITORY/actions/runs/$runId"
if ($LASTEXITCODE -ne 0) { throw 'Could not read the pinned PR workflow run.' }
$source = $runJson | ConvertFrom-Json -AsHashtable
if ([string]$source.id -cne $runId -or
    $source.path -cne '.github/workflows/rust.yml' -or $source.event -cne 'pull_request' -or
    $source.status -cne 'completed' -or $source.conclusion -cne 'success' -or
    $source.head_sha -cne $head) {
    throw 'The source must be a successful Rust desktop PR run for this commit.'
}

if ($Purpose -eq 'TextSize') {
    $package = Join-Path $env:GITHUB_WORKSPACE 'dist'
    $evidence = Join-Path $package 'install-smoke'
    $receipt = 'live-text-size-source.json'
} else {
    $work = Join-Path $env:RUNNER_TEMP 'freely-hosted-onnx'
    New-Item -ItemType Directory -Path $work | Out-Null
    $package = Join-Path $work 'package'
    $evidence = Join-Path $work 'evidence'
    $receipt = 'source-run.json'
}
New-Item -ItemType Directory -Path $package | Out-Null
gh run download $runId --repo $env:GITHUB_REPOSITORY --name $artifact --dir $package
if ($LASTEXITCODE -ne 0) { throw 'Could not download the selected package artifact.' }
New-Item -ItemType Directory -Path $evidence | Out-Null
$digest = $env:EXPECTED_PROVENANCE_SHA256.ToLowerInvariant()
@{
    runId = $source.id
    runAttempt = $source.run_attempt
    headSha = $head
    expectedSourceTree = $tree
    expectedProvenanceSha256 = $digest
    artifact = $artifact
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $evidence $receipt)
if ($Purpose -eq 'TextSize') {
    Add-Content -LiteralPath $env:GITHUB_ENV -Value "FREELY_HOSTED_TEXT_SIZE_SOURCE_TREE=$tree"
    Add-Content -LiteralPath $env:GITHUB_ENV -Value "FREELY_HOSTED_TEXT_SIZE_PROVENANCE_SHA256=$digest"
} else {
    Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "tree=$tree"
}
