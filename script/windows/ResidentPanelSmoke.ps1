function Get-FreelyResidentStatus {
    param([string]$Executable, [string]$Directory)

    $start = [Diagnostics.ProcessStartInfo]::new($Executable, '--display-share-status')
    $start.WorkingDirectory = $Directory
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $probe = [Diagnostics.Process]::Start($start)
    try {
        $output = $probe.StandardOutput.ReadToEndAsync()
        if (!$probe.WaitForExit(4000)) {
            if (!$probe.HasExited) {
                $probe.Kill()
                [void]$probe.WaitForExit(2000)
            }
            return
        }
        if ($probe.ExitCode -eq 0 -and $output.Wait(1000)) {
            $reply = ConvertFrom-Json -InputObject $output.Result -AsHashtable
            if ($reply.Contains('Ok')) {
                $status = $reply['Ok']
                if ($status['active'] -is [bool] -and $status['ready'] -is [bool] -and
                    $status['visible_windows'] -is [long]) {
                    return $status
                }
            }
        }
    }
    finally {
        $probe.Dispose()
    }
}

function Wait-FreelyResidentPanel {
    param($Job, [Diagnostics.Process]$Owner, [string]$Executable, [string]$Directory, [int]$HostedRound)

    $timer = [Diagnostics.Stopwatch]::StartNew()
    $candidateSeen = $false
    while (!$Owner.HasExited -and $timer.Elapsed.TotalSeconds -lt 40) {
        $ids = $Job.ProcessIds()
        if ($ids.Length -eq 2 -and $ids -contains $Owner.Id) {
            $childId = $ids | Where-Object { $_ -ne $Owner.Id }
            $panel = $null
            $keepPanel = $false
            try {
                $panel = [Diagnostics.Process]::GetProcessById($childId)
                [void]$panel.Handle
                $window = $panel.MainWindowHandle
                if ($panel.MainModule.FileName -eq $Executable -and $panel.MainWindowTitle -ceq 'Freely' -and
                    $window -ne [IntPtr]::Zero) {
                    if ($HostedRound -and !$candidateSeen) {
                        $candidateSeen = $true
                        Write-Host "Resident Startup round $HostedRound found the exact native window candidate."
                    }
                    $status = Get-FreelyResidentStatus $Executable $Directory
                    if ($status -and $status['mode'] -ceq 'inactive' -and !$status['active'] -and
                        !$status['ready'] -and $status['visible_windows'] -ge 1 -and
                        !$panel.HasExited -and $Job.ProcessIds() -contains $childId) {
                        $startedAt = $null
                        try { $startedAt = $panel.StartTime }
                        catch { Write-Verbose 'Resident crash identity was unavailable.' }
                        $keepPanel = $true
                        return @{ Process = $panel; Window = $window; Status = $status; StartedAt = $startedAt }
                    }
                }
            }
            catch [ArgumentException], [InvalidOperationException], [ComponentModel.Win32Exception] {
                # The snapshot can race a provisional panel exiting.
                if ($Job.ProcessIds() -contains $childId) { throw }
            }
            finally {
                if ($panel -and !$keepPanel) { $panel.Dispose() }
            }
        }
        Start-Sleep -Milliseconds 200
    }
    if ($Owner.HasExited) {
        throw "Resident owner exited with $($Owner.ExitCode) before its panel became visible."
    }
    throw 'The installed executable did not show an owned native Freely window.'
}

function Wait-FreelyResidentHide {
    param($Job, [Diagnostics.Process]$Owner, [Diagnostics.Process]$Panel, [string]$Executable, [string]$Directory)

    Write-Host 'With the meeting stopped, select Hide Freely for full-display sharing and confirm Hide Freely in the visible panel.'
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$Owner.HasExited -and $timer.Elapsed.TotalSeconds -lt 90) {
        if ($Panel.HasExited) {
            if ($Panel.ExitCode -ne 44) {
                throw "The original resident panel exited with $($Panel.ExitCode) instead of retiring after Hide."
            }
            $ids = $Job.ProcessIds()
            if ($ids.Length -eq 1 -and $ids[0] -eq $Owner.Id) {
                $status = Get-FreelyResidentStatus $Executable $Directory
                if ($status -and $status['mode'] -ceq 'active' -and $status['active'] -and
                    $status['ready'] -and $status['visible_windows'] -eq 0 -and !$Owner.HasExited) {
                    return $status
                }
            }
        }
        Start-Sleep -Milliseconds 200
    }
    throw 'Idle Hide did not leave the original resident owner alone, active and ready with zero visible windows.'
}

function Invoke-FreelyResidentJobCommand {
    param($Job, [string]$Executable, [string]$Directory, [string]$Argument)

    # If the resident owner exits unexpectedly, Show could launch a standalone
    # window. The command must join the same outer Job before it can do that.
    $command = $Job.Start($Executable, $Argument, $Directory)
    try {
        if (!$command.WaitForExit(42000)) { throw "Resident command $Argument timed out." }
        if ($command.ExitCode -ne 0) { throw "Resident command $Argument exited with $($command.ExitCode)." }
    }
    finally {
        $command.Dispose()
    }
}

function Find-FreelyResidentCrash {
    param([int]$PanelId, [datetime]$Started, [string]$Executable, [string]$ExitCodeHex)

    $filter = @{ LogName = 'Application'; ProviderName = 'Application Error'; Id = 1000; StartTime = $Started }
    $creationTime = [uint64]$Started.ToFileTimeUtc()
    $limit = [Diagnostics.Stopwatch]::StartNew()
    do {
        foreach ($record in (Get-WinEvent -FilterHashtable $filter -MaxEvents 16 -ErrorAction SilentlyContinue)) {
            $fields = @{}
            $xml = [xml]$record.ToXml()
            foreach ($field in $xml.Event.EventData.Data) {
                $fields[$field.GetAttribute('Name')] = $field.InnerText
            }
            if ($fields.AppPath -ine $Executable -or
                $fields.ProcessId -notmatch '^0x[0-9a-f]{1,8}$' -or
                $fields.ProcessCreationTime -notmatch '^0x[0-9a-f]{1,16}$' -or
                [Convert]::ToUInt32($fields.ProcessId.Substring(2), 16) -ne $PanelId -or
                [Convert]::ToUInt64($fields.ProcessCreationTime.Substring(2), 16) -ne $creationTime -or
                ("0x" + $fields.ExceptionCode) -ine $ExitCodeHex) {
                continue
            }
            if ($fields.ModuleName -match '^[a-z0-9._-]{1,96}$' -and
                $fields.FaultingOffset -match '^[0-9a-f]{1,16}$') {
                return @{ status = 'matched'; module = $fields.ModuleName; offset = "0x$($fields.FaultingOffset)" }
            }
            return @{ status = 'unsupportedFields' }
        }
        Start-Sleep -Milliseconds 200
    } while ($limit.ElapsedMilliseconds -lt 3000)
    return @{ status = 'unavailable' }
}

function Close-FreelyResidentPanel {
    param(
        $Job, [Diagnostics.Process]$Owner, [Diagnostics.Process]$Panel, [string]$FailureReport,
        [string]$CrashExecutable, $PanelStarted, [scriptblock]$Checkpoint
    )

    $timer = [Diagnostics.Stopwatch]::StartNew()
    $close = [ordered]@{ ownerPid = $Owner.Id; panelPid = $Panel.Id; stage = 'precondition' }
    try {
        $Panel.Refresh()
        $close.jobPidsBeforeClose = @($Job.ProcessIds())
        if ($Owner.HasExited -or $Panel.HasExited -or $close.jobPidsBeforeClose -notcontains $Owner.Id -or
            $close.jobPidsBeforeClose -notcontains $Panel.Id) {
            throw 'The exact resident panel was unavailable for ordinary close.'
        }
        $close.stage = 'postClose'
        $close.closePosted = $Panel.CloseMainWindow()
        if (!$close.closePosted) { throw 'Could not post ordinary close to the visible resident panel.' }

        $close.stage = 'waitPanel'
        if (!$Panel.WaitForExit(15000)) { throw 'Resident panel did not exit after ordinary close.' }
        $close.panelExitCode = $Panel.ExitCode
        if ($close.panelExitCode -ne 0) { throw "Resident panel exited with $($close.panelExitCode) after ordinary close." }

        $close.stage = 'waitOwner'
        if (!$Owner.WaitForExit(15000)) { throw 'Resident owner did not exit after its panel closed.' }
        $close.ownerExitCode = $Owner.ExitCode
        if ($close.ownerExitCode -ne 0) { throw "Resident owner exited with $($close.ownerExitCode) after its panel closed." }

        $close.stage = 'waitJob'
        $close.jobPidsAfterProcessExit = @($Job.ProcessIds())
        $close.remainingJobPids = $close.jobPidsAfterProcessExit
        $jobTimer = [Diagnostics.Stopwatch]::StartNew()
        while ($close.remainingJobPids.Count -ne 0 -and $jobTimer.ElapsedMilliseconds -lt 2000) {
            Start-Sleep -Milliseconds 20
            $close.remainingJobPids = @($Job.ProcessIds())
        }
        if ($close.remainingJobPids.Count -ne 0) { throw 'Resident smoke Job did not empty after ordinary close.' }

        $close.stage = 'finished'
        $close.elapsedMs = $timer.ElapsedMilliseconds
        return $close
    }
    catch {
        $close.elapsedMs = $timer.ElapsedMilliseconds
        $close.panelAtFailure = Get-FreelyResidentExitState $Panel
        $close.ownerAtFailure = Get-FreelyResidentExitState $Owner
        try {
            $close.jobPidsAtFailure = @($Job.ProcessIds())
        }
        catch {
            $close.jobQueryError = $_.Exception.GetType().Name
        }
        if ($CrashExecutable -and $PanelStarted -and $close.panelAtFailure.exitCodeHex -match '^0x[89a-f][0-9a-f]{7}$') {
            try {
                if ($Checkpoint) { & $Checkpoint 'residentCrashEvent' }
                $close.crashEvent = Find-FreelyResidentCrash $Panel.Id $PanelStarted $CrashExecutable $close.panelAtFailure.exitCodeHex
            }
            catch {
                $close.crashEvent = @{ status = 'queryFailed' }
            }
        }
        Write-Host "Resident close failed $($close | ConvertTo-Json -Depth 4 -Compress)"
        try {
            Write-FreelyResidentEvidence $FailureReport $close
        }
        catch {
            Write-Warning "Could not save the resident close failure report. $($_.Exception.Message)"
        }
        throw
    }
}

function Get-FreelyResidentExitState {
    param([Diagnostics.Process]$Process)

    try {
        $exited = $Process.HasExited
        $code = if ($exited) { $Process.ExitCode } else { $null }
        @{
            exited = $exited
            exitCode = $code
            exitCodeHex = if ($exited) { '0x{0:X8}' -f $code } else { $null }
        }
    }
    catch {
        @{ queryError = $_.Exception.GetType().Name }
    }
}

function Initialize-FreelyHostedScreenshotReader {
    if (!('Freely.InstalledTests.HostedSetupScreenshot' -as [type])) {
        $references = @(
            'System.Runtime.dll', 'System.Runtime.InteropServices.dll', 'System.Diagnostics.Process.dll',
            'System.Threading.dll', 'System.Threading.Thread.dll', 'System.Threading.Tasks.dll',
            [Drawing.Bitmap].Assembly.Location, [Drawing.Rectangle].Assembly.Location
        )
        # Newer .NET versions expose GDI+ interfaces through these runtime assemblies.
        $references += @(Get-ChildItem -LiteralPath $PSHOME -Filter 'System.Private.Windows.*.dll' -File |
            ForEach-Object FullName)
        Add-Type -Path (Join-Path $PSScriptRoot 'HostedSetupScreenshot.cs') -ReferencedAssemblies $references
    }
}

function Test-FreelyWelcomeSettingsExist {
    param([string]$ProfileRoot)

    $settings = @(
        (Join-Path $ProfileRoot 'Desktop/settings.json'),
        (Join-Path $ProfileRoot 'Desktop/.settings.json.tmp')
    )
    return (Test-Path -LiteralPath $settings) -contains $true
}

function Save-FreelyHostedSetupScreenshot {
    param(
        $Job, $Initial, [string]$Report, [string]$ProfileRoot,
        [string]$Language, [string]$PreviousFrameSha256
    )

    $evidence = [ordered]@{ schemaVersion = 1; method = 'printWindowClient'; status = 'unavailable' }
    if ($Language) { $evidence.language = $Language }
    if ($PreviousFrameSha256) { $evidence.preSwitchFrameSha256 = $PreviousFrameSha256 }
    try {
        if (Test-FreelyWelcomeSettingsExist $ProfileRoot) {
            $evidence.status = 'skipped'
            $evidence.reason = 'settingsPresent'
            return
        }
        Initialize-FreelyHostedScreenshotReader
        $panel = $Initial.Process
        if ($panel.HasExited -or $Job.ProcessIds() -notcontains $panel.Id) {
            throw 'The installed panel exited before screenshot capture.'
        }
        $frame = [Freely.InstalledTests.HostedSetupScreenshot]::Capture($panel, $Initial.Window)
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $Initial.Window -or
            $panel.MainWindowTitle -cne 'Freely' -or $Job.ProcessIds() -notcontains $panel.Id) {
            throw 'The installed panel changed before publishing its screenshot.'
        }
        if (Test-FreelyWelcomeSettingsExist $ProfileRoot) {
            $evidence.status = 'skipped'
            $evidence.reason = 'settingsPresent'
            return
        }

        $path = [IO.Path]::ChangeExtension($Report, 'png')
        $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($frame.Png)).ToLowerInvariant()
        if ($PreviousFrameSha256 -and $hash -ceq $PreviousFrameSha256) {
            $evidence.reason = 'localizedFrameUnchanged'
            return
        }
        $staged = "$path.$([guid]::NewGuid()).tmp"
        try {
            [IO.File]::WriteAllBytes($staged, $frame.Png)
            [IO.File]::Move($staged, $path)
        }
        finally {
            [IO.File]::Delete($staged)
        }
        $evidence.status = 'captured'
        $evidence.artifact = Split-Path -Leaf $path
        $evidence.width = $frame.Width
        $evidence.height = $frame.Height
        $evidence.panelPid = $panel.Id
        $evidence.sha256 = $hash
    }
    catch {
        $failureCause = $_.Exception.GetBaseException()
        $evidence.reason = switch ($failureCause) {
            { $_ -is [IO.InvalidDataException] } { 'noRenderedClientImage'; break }
            { $_ -is [TimeoutException] } { 'clientReadbackTimeout'; break }
            default { 'captureFailed' }
        }
        $evidence.errorType = $failureCause.GetType().Name
        Write-Warning "Hosted Freely setup screenshot unavailable ($($evidence.reason))."
    }
    finally {
        try {
            Write-FreelyResidentEvidence $Report $evidence
        }
        catch {
            Write-Warning 'Could not save the hosted Freely setup screenshot receipt.'
        }
    }
}

function Assert-FreelyHostedWelcome {
    param(
        $Job, $Initial, [string]$Probe, [string]$Report, [string]$ProfileRoot,
        [bool]$ProfileExisted, [string]$RussianScreenshotReport
    )

    $evidence = [ordered]@{
        schemaVersion = 1; method = 'uiaWelcomeLocale'; initialLanguage = 'en'; status = 'failed'; stage = 'freshProfile'
    }
    try {
        if ($ProfileExisted -or (Test-FreelyWelcomeSettingsExist $ProfileRoot)) {
            throw 'The hosted welcome check requires a fresh Freely profile.'
        }
        $evidence.stage = 'probeAvailable'
        if (!(Test-Path -LiteralPath $Probe -PathType Leaf)) {
            throw 'The native hosted welcome probe was not built.'
        }
        $evidence.stage = 'boundWindow'
        $panel = $Initial.Process
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $Initial.Window -or
            $panel.MainWindowTitle -cne 'Freely' -or $Job.ProcessIds() -notcontains $panel.Id) {
            throw 'The owned Freely window changed before UI Automation.'
        }
        $evidence.panelPid = $panel.Id

        $englishFrameHash = $null
        if ($RussianScreenshotReport) {
            try {
                Initialize-FreelyHostedScreenshotReader
                $frame = [Freely.InstalledTests.HostedSetupScreenshot]::Capture($panel, $Initial.Window)
                $englishFrameHash = [Convert]::ToHexString(
                    [Security.Cryptography.SHA256]::HashData($frame.Png)).ToLowerInvariant()
            }
            catch {
                Write-Warning 'Could not read the same-window English baseline for the Russian screenshot.'
            }
        }
        $evidence.stage = 'readUiAutomation'
        $start = [Diagnostics.ProcessStartInfo]::new([IO.Path]::GetFullPath($Probe))
        $start.UseShellExecute = $false
        $start.ArgumentList.Add($Initial.Window.ToInt64().ToString([Globalization.CultureInfo]::InvariantCulture))
        $start.ArgumentList.Add($panel.Id.ToString([Globalization.CultureInfo]::InvariantCulture))
        $process = [Diagnostics.Process]::Start($start)
        try {
            if (!$process.WaitForExit(12000)) {
                if (!$process.HasExited) {
                    $process.Kill()
                    [void]$process.WaitForExit(2000)
                }
                throw 'Hosted welcome UI Automation did not return before its deadline.'
            }
            $evidence.probeExitCode = $process.ExitCode
            if ($process.ExitCode -ne 0) {
                if ($process.ExitCode -eq 5) { $evidence.stage = 'waitForActivePanel' }
                elseif ($process.ExitCode -eq 6) { $evidence.stage = 'invokeLanguageSwitch' }
                elseif ($process.ExitCode -ge 31 -and $process.ExitCode -le 45) {
                    $evidence.stage = 'observeRussianWelcome'
                }
                throw "Hosted welcome UI Automation failed (probe exit $($process.ExitCode))."
            }
        }
        finally {
            $process.Dispose()
        }
        $evidence.stage = 'verifyUnchanged'
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $Initial.Window -or
            $panel.MainWindowTitle -cne 'Freely' -or $Job.ProcessIds() -notcontains $panel.Id -or
            (Test-FreelyWelcomeSettingsExist $ProfileRoot)) {
            throw 'The owned first-run Freely window or profile changed during UI Automation.'
        }
        if ($RussianScreenshotReport -and $englishFrameHash) {
            Save-FreelyHostedSetupScreenshot $Job $Initial $RussianScreenshotReport $ProfileRoot 'ru' $englishFrameHash
            if (Test-Path -LiteralPath $RussianScreenshotReport -PathType Leaf) {
                $evidence.russianScreenshotReport = Split-Path -Leaf $RussianScreenshotReport
            }
        }
        $evidence.stage = 'finished'
        $evidence.status = 'passed'
        $evidence.finalLanguage = 'ru'
        $evidence.verifiedLanguages = @('en', 'ru')
        $evidence.disclosure = $true
        $evidence.localTranscriptionInvokable = $true
        $evidence.connectAiInvokable = $true
    }
    finally {
        Write-FreelyResidentEvidence $Report $evidence
    }
}

function Invoke-FreelyResidentSmoke {
    param(
        [string]$Executable, [string]$Directory, [string]$Report, [string]$Mode,
        [string]$SetupCaptureReport, [string]$SetupProfileRoot,
        [string]$WelcomeProbe, [string]$WelcomeReport, [bool]$SetupProfileExisted, [scriptblock]$Checkpoint
    )

    if (!('Freely.InstalledTests.ResidentSmokeJob' -as [type])) {
        Add-Type -Path (Join-Path $PSScriptRoot 'ResidentSmokeJob.cs')
    }
    $preflight = Get-FreelyResidentStatus $Executable $Directory
    if (!$preflight -or $preflight['mode'] -cne 'inactive' -or $preflight['active'] -or
        $preflight['ready'] -or $preflight['visible_windows'] -ne 0) {
        throw 'Resident smoke requires a disposable Windows profile with Freely closed and display sharing inactive.'
    }
    $rounds = @()
    $ordinaryRounds = if ($Mode -eq 'ManualHide') { 1 } else { 2 }
    $roundCount = if ($WelcomeProbe) { $ordinaryRounds + 1 } else { $ordinaryRounds }
    $startupFailure = $null
    $welcomeFailure = $null
    $welcomeRetirement = $null
    $traceHostedStartup = $Mode -eq 'Startup' -and $env:GITHUB_ACTIONS -ceq 'true' -and
        $env:RUNNER_ENVIRONMENT -ceq 'github-hosted'
    for ($i = 0; $i -lt $roundCount; $i++) {
        $isWelcomeRound = $i -eq $ordinaryRounds
        if ($Checkpoint) { & $Checkpoint "residentRound$($i + 1)" }
        $job = [Freely.InstalledTests.ResidentSmokeJob]::new()
        $owner = $null
        $initial = $null
        $replacement = $null
        $failure = $null
        try {
            $roundNumber = $i + 1
            $closeTrace = "$Report.round-$roundNumber.close-trace.log"
            $priorCloseTrace = $env:FREELY_HOSTED_RESIDENT_CLOSE_TRACE
            $hostedRound = 0
            try {
                if ($traceHostedStartup) {
                    $hostedRound = $roundNumber
                    $env:FREELY_HOSTED_RESIDENT_CLOSE_TRACE = $closeTrace
                    Write-Host "Resident Startup round $roundNumber is launching the installed executable without arguments."
                }
                $launchArguments = if ($Mode -eq 'Startup') { '' } else { '--resident-panel' }
                $owner = $job.Start($Executable, $launchArguments, $Directory)
            }
            finally {
                if ($traceHostedStartup) { $env:FREELY_HOSTED_RESIDENT_CLOSE_TRACE = $priorCloseTrace }
            }
            $initial = Wait-FreelyResidentPanel $job $owner $Executable $Directory $hostedRound
            if ($hostedRound) { Write-Host "Resident Startup round $hostedRound verified visible status." }
            $panel = $initial.Process
            $round = [ordered]@{
                launchWithoutArguments = ($launchArguments -ceq '')
                ownerPid = $owner.Id
                initialPanelPid = $panel.Id
                initialVisibleWindows = $initial.Status['visible_windows']
            }
            if ($Mode -eq 'Startup' -and $i -eq 0) {
                $duplicate = $job.Start($Executable, '', $Directory)
                try {
                    if (!$duplicate.WaitForExit(15000) -or $duplicate.ExitCode -ne 0 -or
                        $owner.HasExited -or $panel.HasExited) {
                        throw 'A repeated normal launch did not leave the original Freely owner and panel running.'
                    }
                    $round.duplicateLaunchExitCode = $duplicate.ExitCode
                }
                finally {
                    $duplicate.Dispose()
                }
            }
            if ($SetupCaptureReport -and $i -eq 0) {
                Save-FreelyHostedSetupScreenshot $job $initial $SetupCaptureReport $SetupProfileRoot
            }
            if ($isWelcomeRound) {
                try {
                    $russianScreenshotReport = if ($SetupCaptureReport) {
                        [IO.Path]::ChangeExtension($SetupCaptureReport, 'ru.json')
                    }
                    Assert-FreelyHostedWelcome $job $initial $WelcomeProbe $WelcomeReport $SetupProfileRoot `
                        $SetupProfileExisted $russianScreenshotReport
                }
                catch {
                    $welcomeFailure = $_
                    Write-Warning "Hosted welcome check failed. $($_.Exception.Message)"
                }
            }
            if ($Mode -eq 'ManualHide') {
                $hidden = Wait-FreelyResidentHide $job $owner $panel $Executable $Directory
                $round.hide = [ordered]@{
                    retiredPanelExitCode = $panel.ExitCode
                    remainingJobPids = @($owner.Id)
                    status = $hidden
                }
                Invoke-FreelyResidentJobCommand $job $Executable $Directory '--end-display-share'
                $unlocked = Get-FreelyResidentStatus $Executable $Directory
                $ids = $job.ProcessIds()
                if ($owner.HasExited -or $ids.Length -ne 1 -or $ids[0] -ne $owner.Id -or
                    !$unlocked -or $unlocked['mode'] -cne 'awaiting_show' -or $unlocked['active'] -or
                    $unlocked['ready'] -or $unlocked['reason'] -cne 'awaiting_show' -or
                    $unlocked['visible_windows'] -ne 0) {
                    throw 'Unlock did not leave the original resident owner awaiting Show with zero visible windows.'
                }
                Invoke-FreelyResidentJobCommand $job $Executable $Directory '--show'
                $replacement = Wait-FreelyResidentPanel $job $owner $Executable $Directory
                if ($replacement.Process.Id -eq $panel.Id) {
                    throw 'Recovery did not start a distinct panel process under the original owner.'
                }
                $panel = $replacement.Process
                $round.unlock = $unlocked
                $round.recoveredPanelPid = $panel.Id
                $round.recoveredVisibleWindows = $replacement.Status['visible_windows']
            }
            $crashExecutable = if ($traceHostedStartup) { $Executable }
            $startedAt = if ($replacement) { $replacement.StartedAt } else { $initial.StartedAt }
            $round.close = Close-FreelyResidentPanel $job $owner $panel "$Report.round-$($i + 1).close-failure.json" $crashExecutable $startedAt $Checkpoint
            if ($hostedRound) {
                $stageLabel = if ($isWelcomeRound) { 'welcome panel retirement' } else { 'ordinary close' }
                Write-Host "Resident Startup round $hostedRound verified $stageLabel."
            }
            if ($isWelcomeRound) {
                $welcomeRetirement = $round
                $round.welcomeSettingsUnchanged = !(Test-FreelyWelcomeSettingsExist $SetupProfileRoot)
                if (!$round.welcomeSettingsUnchanged) {
                    throw 'The welcome language switch wrote settings before the panel retired.'
                }
            }
            else { $rounds += $round }
        }
        catch {
            $failure = $_
            if ($traceHostedStartup) {
                foreach ($trace in @([IO.Path]::ChangeExtension($closeTrace, 'owner.log'), $closeTrace)) {
                    if (Test-Path -LiteralPath $trace -PathType Leaf) {
                        Write-Host "Resident process trace $(Split-Path -Leaf $trace)"
                        Get-Content -LiteralPath $trace -TotalCount 64 -ErrorAction SilentlyContinue | Write-Host
                    }
                }
            }
            if (!$WelcomeProbe) { throw }
            if ($isWelcomeRound) {
                if (!$welcomeFailure) { $welcomeFailure = $failure }
            }
            elseif (!$startupFailure) {
                $startupFailure = $failure
            }
        }
        finally {
            try {
                $job.Stop()
            }
            catch {
                if (!$failure) { throw }
                Write-Warning "Resident test Job cleanup also failed. $($_.Exception.Message)"
                throw $failure
            }
            finally {
                $job.Dispose()
                if ($replacement) { $replacement.Process.Dispose() }
                if ($initial) { $initial.Process.Dispose() }
                if ($owner) { $owner.Dispose() }
            }
        }
    }
    Write-FreelyResidentEvidence $Report ([ordered]@{
        schemaVersion = 1; mode = $Mode; rounds = $rounds
        ordinaryClosePassed = !$startupFailure -and $rounds.Count -eq $ordinaryRounds
        welcomeRetirement = $welcomeRetirement
    })
    if ($startupFailure) { throw $startupFailure }
    if ($welcomeFailure) { throw $welcomeFailure }
}

function Write-FreelyResidentEvidence {
    param([string]$Report, $Evidence)

    $stream = [IO.File]::Open($Report, [IO.FileMode]::CreateNew)
    try {
        $body = $Evidence | ConvertTo-Json -Depth 6
        $bytes = [Text.Encoding]::UTF8.GetBytes($body)
        $stream.Write($bytes, 0, $bytes.Length)
    }
    finally {
        $stream.Dispose()
    }
}
