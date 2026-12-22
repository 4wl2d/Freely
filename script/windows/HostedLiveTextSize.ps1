function Assert-FreelyHostedLiveTextSizeReceipt {
    param([Collections.IDictionary]$Receipt)

    if ($Receipt['schemaVersion'] -ne 1 -or $Receipt['status'] -cne 'observed') {
        throw 'The live Text size probe did not observe the installed compact panel change.'
    }
    $verifiedRoutes = 0
    foreach ($key in @('hostedFrameVerified', 'directOriginalVerified', 'directSuccessorVerified')) {
        if ($Receipt[$key] -isnot [bool]) {
            throw 'The live Text size probe has an invalid Settings window ownership flag.'
        }
        if ($Receipt[$key]) { $verifiedRoutes++ }
    }
    if ($verifiedRoutes -ne 1) {
        throw 'The live Text size probe did not confirm exactly one Settings window ownership route.'
    }
    foreach ($key in @('writeAttempted', 'restoreAttempted', 'restoreVerified')) {
        if ($Receipt[$key] -isnot [bool] -or !$Receipt[$key]) {
            throw 'The live Text size probe did not confirm change and restoration.'
        }
    }
    if ($Receipt['mutationPending'] -isnot [bool] -or $Receipt['mutationPending']) {
        throw 'The live Text size probe still records a pending mutation.'
    }

    $original = $Receipt['baseline']
    foreach ($phase in @('baseline', 'scaled', 'restored')) {
        $sample = $Receipt[$phase]
        if ($sample -isnot [Collections.IDictionary]) {
            throw 'The live Text size proof is missing an exact panel sample.'
        }
        foreach ($key in @('sliderValue', 'winrtFactor', 'dpi', 'clientWidth', 'clientHeight')) {
            $value = $sample[$key]
            if (($value -isnot [long] -and $value -isnot [int] -and $value -isnot [double]) -or
                ![double]::IsFinite([double]$value) -or $value -le 0) {
                throw 'The live Text size proof contains invalid panel measurements.'
            }
        }
        $factor = if ($phase -ceq 'scaled') { 2 } else { 1 }
        $expectedHeight = [Math]::Round(108 * $factor * $sample['dpi'] / 96, [MidpointRounding]::AwayFromZero)
        if ($sample['sliderValue'] -ne (100 * $factor) -or
            [Math]::Abs($sample['winrtFactor'] - $factor) -ge 0.000001 -or
            $sample['dpi'] -ne $original['dpi'] -or $sample['clientWidth'] -ne [Math]::Round(480 * $factor * $sample['dpi'] / 96, [MidpointRounding]::AwayFromZero) -or
            $sample['clientHeight'] -ne $expectedHeight) {
            throw 'WinRT and the exact compact client geometry did not prove 100%, 200%, and restoration at fixed DPI.'
        }
    }
}

function Invoke-FreelyHostedLiveTextSize {
    param($Job, $Initial, [string]$Executable, [string]$Directory, [string]$Probe)

    if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or
        $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
        $env:FREELY_HOSTED_TEXT_SIZE_LIVE -cne '1' -or
        [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine 'Arm64' -or
        [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine 'Arm64') {
        throw 'Live Text size proof requires the explicit disposable native hosted ARM64 dispatch.'
    }

    Assert-FreelyFixturePath $Directory
    Assert-FreelyFixturePath $Probe
    $receiptPath = Join-Path $Directory 'live-text-size.json'
    if (Test-Path -LiteralPath $receiptPath) {
        throw 'A live Text size receipt already exists in the evidence directory.'
    }

    $reader = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
    try {
        $details = & $reader -NoProfile -NonInteractive -File (Join-Path $PSScriptRoot 'Read-HostedSettingsRegistration.ps1') -IncludeActivationIdentity 2>$null
        if ($LASTEXITCODE -ne 0) { throw 'Settings registration reader failed.' }
        $registration = ConvertFrom-Json -InputObject $details -AsHashtable
    }
    catch { throw 'Could not read Settings registration for the current user.' }
    $identity = [string]$registration['activationIdentity']
    if ($registration['currentUserPackage'] -cne 'matched' -or
        $registration['settingsApplication'] -cne 'matched' -or
        $identity -cnotmatch '^[A-Za-z0-9._-]+![A-Za-z0-9._-]+$') {
        throw 'Could not pin packaged System Settings activation for the current user.'
    }

    $panel = $Initial.Process
    $panel.Refresh()
    if ($panel.HasExited -or !$Initial.StartedAt -or $panel.StartTime -ne $Initial.StartedAt -or
        $panel.MainWindowHandle -ne $Initial.Window -or $Initial.Window -eq [IntPtr]::Zero -or
        $panel.MainModule.FileName -ine $Executable -or $Job.ProcessIds() -notcontains $panel.Id) {
        throw 'The live Text size probe requires the exact held installed compact panel.'
    }
    $cutoff = 0L
    $frequency = [Diagnostics.Stopwatch]::Frequency
    $probeBudgetMs = 180000
    # Preserve the native probe's bounded restoration time before the smoke watchdog can kill the worker.
    if (![long]::TryParse($env:FREELY_HOSTED_SMOKE_WORKER_DUE_TICKS, [ref]$cutoff) -or
        $cutoff - [Diagnostics.Stopwatch]::GetTimestamp() -lt 210L * $frequency) {
        throw 'The smoke watchdog cannot reserve enough time for the live Text size probe and restoration.'
    }

    $culture = [Globalization.CultureInfo]::InvariantCulture
    $start = [Diagnostics.ProcessStartInfo]::new($Probe)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in @(
        '--packaged-live-scale',
        $Initial.Window.ToInt64().ToString($culture),
        $panel.Id.ToString($culture),
        $Initial.StartedAt.ToFileTimeUtc().ToString($culture),
        $Executable,
        $receiptPath
    )) {
        $start.ArgumentList.Add($argument)
    }
    $process = $null
    try {
        $process = [Diagnostics.Process]::Start($start)
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $inputFailed = $false
        try { $process.StandardInput.WriteLine($identity) }
        catch { $inputFailed = $true }
        finally {
            try { $process.StandardInput.Close() }
            catch { $inputFailed = $true }
        }
        if (!$process.WaitForExit($probeBudgetMs)) {
            throw 'The native Text size probe exceeded its execution and restoration budget.'
        }
        [void]$stdout.GetAwaiter().GetResult()
        [void]$stderr.GetAwaiter().GetResult()
        if ($inputFailed) { throw 'Could not finish sending the packaged Settings identity.' }
        if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $receiptPath -PathType Leaf)) {
            throw 'The native Text size probe did not confirm the change and restoration. See its retained receipt.'
        }
        $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json -AsHashtable
        Assert-FreelyHostedLiveTextSizeReceipt $receipt
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $Initial.Window -or
            $Job.ProcessIds() -notcontains $panel.Id) {
            throw 'The same installed compact panel was not retained after Text size restoration.'
        }
        Split-Path -Leaf $receiptPath
    }
    finally {
        if ($process) { $process.Dispose() }
        if (!(Test-Path -LiteralPath $receiptPath)) {
            Write-FreelyResidentEvidence $receiptPath @{
                schemaVersion = 1; status = 'failed'; reason = 'nativeReceiptUnavailable'
                hostedFrameVerified = $null; directOriginalVerified = $null; directSuccessorVerified = $null
                writeAttempted = $null; mutationPending = $null; restoreAttempted = $null
                restoreVerified = $null; baseline = $null; scaled = $null; restored = $null
            }
        }
    }
}
