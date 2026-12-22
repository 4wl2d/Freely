function Invoke-FreelyHostedMeetingAction {
    param([string]$Probe, $Initial, [string]$Action, $Proof)

    $start = [Diagnostics.ProcessStartInfo]::new($Probe)
    $start.UseShellExecute = $false
    $start.ArgumentList.Add($Initial.Window.ToInt64().ToString([Globalization.CultureInfo]::InvariantCulture))
    $start.ArgumentList.Add($Initial.Process.Id.ToString([Globalization.CultureInfo]::InvariantCulture))
    $start.ArgumentList.Add($Action)
    try { $actionProcess = [Diagnostics.Process]::Start($start) }
    catch {
        $Proof.failedProbe = @{ action = $Action; status = 'couldNotStart' }
        throw
    }
    try {
        if (!$actionProcess.WaitForExit(12000)) {
            $Proof.failedProbe = @{ action = $Action; status = 'timedOut' }
            if (!$actionProcess.HasExited) { $actionProcess.Kill() }
            [void]$actionProcess.WaitForExit(2000)
            throw "The hosted owned-meeting action $Action timed out."
        }
        if ($Action -cin @('observe-privacy-on', 'observe-privacy-off') -and $actionProcess.ExitCode -in @(0, 12)) {
            # The probe found the requested toggle state with a platform warning (12) or without one (0).
            return $actionProcess.ExitCode -eq 12
        }
        if ($actionProcess.ExitCode -ne 0) {
            $Proof.failedProbe = @{ action = $Action; status = 'exited'; exitCode = $actionProcess.ExitCode }
            throw "The hosted owned-meeting action $Action failed with exit $($actionProcess.ExitCode)."
        }
    }
    finally {
        $actionProcess.Dispose()
    }
}

function Confirm-FreelyHostedPrivacy {
    param($Evidence)

    foreach ($off in @($Evidence.before, $Evidence.restored)) {
        if (($null -ne $off.Affinity -and $off.Affinity -ne 0) -or $off.Desktop -ceq 'underlay') {
            throw 'Freely remained excluded with privacy off.'
        }
    }
    $on = $Evidence.enabled
    if (!$Evidence.enabledWarning -and $null -ne $on.Affinity -and $on.Affinity -ne 0x11) {
        throw 'Freely did not report the missing exclusion affinity.'
    }
    if ($Evidence.printWindowTransition -cne 'detail/noDetail/detail') {
        throw 'The direct client capture did not hide and restore the original meeting.'
    }
    if ($Evidence.before.Desktop -ceq 'detail' -and $Evidence.restored.Desktop -ceq 'noDetail') {
        throw 'The original visible meeting did not return to the desktop capture.'
    }
    if ($Evidence.before.Desktop -cne 'detail' -or $Evidence.restored.Desktop -cne 'detail') {
        return 'noVisibleBaseline'
    }
    $frames = @($Evidence.before, $on, $Evidence.restored)
    if ($on.Desktop -ceq 'underlay') {
        foreach ($frame in $frames) {
            if (!$frame.Samples -or $frame.ForegroundMatches -ne $frame.Samples) {
                return 'unverifiedDesktop'
            }
        }
        return 'excluded'
    }
    if ($on.Desktop -ceq 'noDetail') { return 'noDetailButNoUnderlay' }
    if ($on.Desktop -ceq 'detail') {
        # Only classify a non-responsive desktop if every sample in all
        # three frames stayed identical under a verified topmost marker.
        # Preserve the actual measurements. A single responsive control
        # frame or missing calibration leaves this a capture failure.
        $staticFrames = @($frames | Where-Object {
            $_.Samples -gt 0 -and $_.UnchangedWithForeground -eq $_.Samples -and
                $null -ne $_.ForegroundMatches -and $_.ForegroundMatches -lt $_.Samples
        })
        if ($staticFrames.Count -eq 3) { return 'unresponsiveDesktop' }
        if (!$Evidence.enabledWarning -or $on.Affinity -eq 0x11) {
            throw 'The composed desktop capture still contained detail from the visible meeting with exclusion requested.'
        }
        return 'limited'
    }
    return 'captureUnavailable'
}

function Set-FreelyHostedGuideFixture {
    param([string]$SettingsPath)

    Assert-FreelyFixturePath $SettingsPath
    $settings = Get-Content -LiteralPath $SettingsPath -Raw | ConvertFrom-Json -AsHashtable
    if ($settings['format'] -cne 'freely-desktop' -or $settings['schemaVersion'] -ne 1 -or
        $settings['interfaceLanguage'] -cne 'en' -or $settings['preferences']['onboardingCompleted'] -ne $false -or
        $settings['windowsSetup'] -cne 'audio') {
        throw 'The installed Welcome did not write the expected disposable v1 settings.'
    }
    foreach ($key in @('cloudSpeech', 'localAnswer', 'apiAnswer', 'customAnswer', 'grokBuildAnswer', 'chatgptAnswer')) {
        if ($settings[$key]) { throw 'The hosted fixture requires a profile without existing connections.' }
    }
    # A disposable, device-independent selection and no-auth loopback route
    # let the guide reach Review without a model, vault, recording or request.
    # This launch only observes Start. The owned meeting below always uses a
    # missing application and a separate process.
    $audio = $settings['preferences']['audio']
    $audio['microphoneEnabled'] = $false
    $audio['systemAudioEnabled'] = $true
    $audio['systemScope'] = 'allSystemAudio'
    [void]$audio.Remove('applicationBundleID')
    [void]$audio.Remove('microphoneDeviceUID')
    $settings['preferences']['ai']['automaticAnswers'] = $false
    $settings['preferences']['ai']['answerLanguage'] = 'English'
    $settings['cloudSpeech'] = [ordered]@{
        provider = 'openAiCompatibleTranscription'
        region = 'customEndpoint'
        credentialId = [guid]::NewGuid().ToString()
        model = 'freely-hosted-no-source'
        compatibleEndpoint = @{
            url = 'http://127.0.0.1:9/v1/audio/transcriptions'
            authentication = 'noAuth'
        }
    }
    Set-FreelyHostedProfile $SettingsPath $settings
}

function Set-FreelyHostedUnavailableApplication {
    param([string]$SettingsPath, [string]$GuideProfile)
    Assert-FreelyFixturePath $SettingsPath
    $expected = [System.Text.Json.Nodes.JsonNode]::Parse($GuideProfile)
    [void]$expected.Remove('windowsSetup')
    $expected['preferences']['onboardingCompleted'] = [System.Text.Json.Nodes.JsonValue]::Create[bool]($true)
    $text = Get-Content -LiteralPath $SettingsPath -Raw
    $actual = [System.Text.Json.Nodes.JsonNode]::Parse($text)
    if (![System.Text.Json.Nodes.JsonNode]::DeepEquals($expected, $actual)) {
        throw 'Guided setup did not commit exactly the reviewed profile.'
    }
    $settings = $text | ConvertFrom-Json -AsHashtable
    $audio = $settings['preferences']['audio']
    if ($audio['microphoneEnabled'] -or $audio['applicationBundleID']) {
        throw 'The hosted meeting requires a disabled microphone and no application.'
    }
    $audio['systemScope'] = 'application'
    $digest = Set-FreelyHostedProfile $SettingsPath $settings
    # Fail closed before any UIA Start action if the readback still contains
    # the source used solely to preview the guided setup.
    $expected['preferences']['audio']['systemScope'] = [System.Text.Json.Nodes.JsonValue]::Create[string]('application')
    $committed = [System.Text.Json.Nodes.JsonNode]::Parse((Get-Content -LiteralPath $SettingsPath -Raw))
    if (![System.Text.Json.Nodes.JsonNode]::DeepEquals($expected, $committed)) {
        throw 'The unavailable-source meeting profile could not be confirmed.'
    }
    $digest
}

function Set-FreelyHostedProfile {
    param([string]$SettingsPath, $Settings)
    $staged = "$SettingsPath.hosted-$([guid]::NewGuid()).tmp"
    try {
        $null = New-FreelyFixtureFile $staged ($settings | ConvertTo-Json -Depth 32)
        [IO.File]::Replace($staged, $SettingsPath, [NullString]::Value)
    }
    finally {
        if (Test-Path -LiteralPath $staged -PathType Leaf) { Remove-Item -LiteralPath $staged }
    }
    (Get-FileHash -LiteralPath $SettingsPath -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Confirm-FreelyHostedNextAnswerLanguage {
    param([string]$SettingsPath, [string]$BeforeText)

    Assert-FreelyFixturePath $SettingsPath
    $expected = [System.Text.Json.Nodes.JsonNode]::Parse($BeforeText)
    $expected['preferences']['ai']['answerLanguage'] = [System.Text.Json.Nodes.JsonValue]::Create[string]('Russian')
    $actual = [System.Text.Json.Nodes.JsonNode]::Parse((Get-Content -LiteralPath $SettingsPath -Raw))
    if (![System.Text.Json.Nodes.JsonNode]::DeepEquals($expected, $actual)) {
        throw 'The hosted language control did not persist Russian as the only settings change.'
    }
    (Get-FileHash -LiteralPath $SettingsPath -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-FreelyHostedMeetingTrace {
    param([string]$TraceDirectory, [int]$ProcessId)

    $reports = @(Get-ChildItem -LiteralPath $TraceDirectory -File -Filter 'automatic-help-*.json')
    if ($reports.Count -ne 1 -or
        $reports[0].Name -cnotmatch "^automatic-help-$ProcessId-([0-9a-f-]{36})\.json$") {
        throw 'The trace directory did not contain exactly one report from the pinned session PID.'
    }
    $session = $Matches[1]
    $sessionUuid = [guid]::Empty
    if (![guid]::TryParseExact($session, 'D', [ref]$sessionUuid) -or $sessionUuid -eq [guid]::Empty) {
        throw 'The pinned session report did not use a valid session UUID.'
    }
    $report = $reports[0]
    $trace = Get-Content -LiteralPath $report.FullName -Raw | ConvertFrom-Json -AsHashtable
    if ($trace['schemaVersion'] -ne 1 -or $trace['sessionId'] -cne $session -or
        $trace['traceComplete'] -isnot [bool] -or !$trace['traceComplete'] -or
        !$trace['sessionStart'] -or !$trace['sessionStop'] -or
        $trace['sessionStart']['recordId'] -ge $trace['sessionStop']['recordId']) {
        throw 'The pinned session did not record ordered Start and End boundaries.'
    }
    foreach ($key in @('automaticHelp', 'answerTiming', 'transcriptTiming')) {
        if ($trace[$key] -isnot [array] -or $trace[$key].Count -ne 0) {
            throw 'The unavailable-source session did not preserve the expected empty activity trace.'
        }
    }
    @{
        sessionId = $session
        file = $report.Name
        sha256 = (Get-FileHash -LiteralPath $report.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        startRecordId = $trace['sessionStart']['recordId']
        stopRecordId = $trace['sessionStop']['recordId']
    }
}

function Invoke-FreelyHostedOwnedMeetingSmoke {
    param(
        [string]$Executable, [string]$ExeSha256, [string]$Directory, [string]$Probe,
        [string]$ProfileRoot, [bool]$ProfileExisted, [string]$Report, [scriptblock]$Checkpoint,
        [string]$LiveTextSizeProbe
    )

    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $ProfileExisted) {
        throw 'The owned-meeting smoke requires a fresh disposable GitHub-hosted Windows profile.'
    }
    $local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    $settingsPath = Join-Path $ProfileRoot 'Desktop/settings.json'
    if (!$local -or $ProfileRoot -ne (Join-Path $local 'Freely') -or
        (Test-Path -LiteralPath $settingsPath) -or
        !(Test-Path -LiteralPath $Probe -PathType Leaf) -or
        (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash.ToLowerInvariant() -cne $ExeSha256) {
        throw 'The hosted owned-meeting fixture could not bind the fresh profile and installed executable.'
    }
    . (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')
    Assert-FreelyFixturePath $local
    $state = Get-FreelyResidentStatus $Executable $Directory
    if (!$state -or $state['mode'] -cne 'inactive' -or $state['active'] -or $state['visible_windows'] -ne 0) {
        throw 'The hosted owned-meeting fixture requires an inactive profile and no visible Freely windows.'
    }

    $proof = [ordered]@{
        schemaVersion = 1; status = 'failed'; stage = 'welcome'
        scenario = 'unavailableApplication'; launchWithoutArguments = $true
        executableSha256 = $ExeSha256
    }
    $oldMode = $env:FREELY_SEPARATE_LOCAL_SESSION
    $oldTrace = $env:FREELY_BENCHMARK_SCENE_DIR
    $job = [Freely.InstalledTests.ResidentSmokeJob]::new()
    $processes = [Collections.Generic.List[Diagnostics.Process]]::new()
    try {
        $env:FREELY_SEPARATE_LOCAL_SESSION = $null
        $env:FREELY_BENCHMARK_SCENE_DIR = $null
        if ($Checkpoint) { & $Checkpoint 'ownedWelcome' }
        $welcome = $job.Start($Executable, '', $Directory)
        $processes.Add($welcome)
        $initial = Wait-FreelyResidentPanel $job $welcome $Executable $Directory 0
        $processes.Add($initial.Process)
        Invoke-FreelyHostedMeetingAction $Probe $initial 'commit-welcome' $proof
        $wait = [Diagnostics.Stopwatch]::StartNew()
        while (!(Test-Path -LiteralPath $settingsPath -PathType Leaf) -and
            !$initial.Process.HasExited -and $wait.ElapsedMilliseconds -lt 5000) {
            Start-Sleep -Milliseconds 50
        }
        if (!(Test-Path -LiteralPath $settingsPath -PathType Leaf)) {
            throw 'The installed Welcome did not commit settings.'
        }
        $null = Close-FreelyResidentPanel $job $welcome $initial.Process "$Report.welcome-close-failure.json" $Executable $initial.StartedAt $Checkpoint

        $proof.stage = 'settings'
        if ($Checkpoint) { & $Checkpoint 'ownedSettings' }
        $proof.guideFixtureSha256 = Set-FreelyHostedGuideFixture $settingsPath
        $guideProfile = Get-Content -LiteralPath $settingsPath -Raw
        $proof.stage = 'resumeSetup'
        $guide = $job.Start($Executable, '', $Directory)
        $processes.Add($guide)
        $initial = Wait-FreelyResidentPanel $job $guide $Executable $Directory 0
        $processes.Add($initial.Process)
        foreach ($action in @('guide-audio', 'guide-speech', 'observe-optional-ai', 'guide-transcription', 'observe-ready')) {
            $proof.stage = $action
            Invoke-FreelyHostedMeetingAction $Probe $initial $action $proof
        }
        if (@($job.ProcessIds()).Count -ne 2) { throw 'Setup unexpectedly started a session child.' }
        $null = Close-FreelyResidentPanel $job $guide $initial.Process "$Report.guide-close-failure.json" $Executable $initial.StartedAt $Checkpoint
        $proof.stage = 'selectUnavailableApplication'
        $proof.settingsSha256 = Set-FreelyHostedUnavailableApplication $settingsPath $guideProfile
        $proof.guide = @{ resumed = 'audio'; providerChoice = 'transcriptionOnly'; readyObserved = $true }
        $traceDirectory = (New-Item -ItemType Directory -Path (Join-Path $Directory "owned-meeting-$([guid]::NewGuid())")).FullName
        $proof.traceDirectory = Split-Path -Leaf $traceDirectory
        $env:FREELY_BENCHMARK_SCENE_DIR = $traceDirectory
        $owner = $job.Start($Executable, '', $Directory)
        $processes.Add($owner)
        $initial = Wait-FreelyResidentPanel $job $owner $Executable $Directory 0
        $panel = $initial.Process
        $processes.Add($panel)
        $proof.ownerPid = $owner.Id
        $proof.panelPid = $panel.Id

        $proof.stage = 'startMeeting'
        if ($Checkpoint) { & $Checkpoint 'ownedStartMeeting' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'start-meeting' $proof
        $proof.stage = 'confirmSpeech'
        if ($Checkpoint) { & $Checkpoint 'ownedConfirmSpeech' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'confirm-speech' $proof
        $proof.stage = 'observeRecovering'
        if ($Checkpoint) { & $Checkpoint 'ownedObserveRecovering' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-recovering' $proof
        $proof.stage = 'bindSession'
        if ($Checkpoint) { & $Checkpoint 'ownedBindSession' }
        $ids = @($job.ProcessIds())
        $childIds = @($ids | Where-Object { $_ -ne $owner.Id -and $_ -ne $panel.Id })
        if ($ids.Count -ne 3 -or $childIds.Count -ne 1 -or $ids -notcontains $owner.Id -or $ids -notcontains $panel.Id) {
            throw 'The installed Start did not produce exactly one session child alongside its resident owner and panel.'
        }
        $child = [Diagnostics.Process]::GetProcessById($childIds[0])
        $processes.Add($child)
        [void]$child.Handle
        $childInfo = Get-CimInstance Win32_Process -Filter "ProcessId=$($child.Id)" -OperationTimeoutSec 10
        if ($child.HasExited -or $child.MainModule.FileName -ne $Executable -or
            !$childInfo -or $childInfo.ParentProcessId -ne $panel.Id -or
            $job.ProcessIds() -notcontains $child.Id -or $child.StartTime -lt $panel.StartTime) {
            throw 'Could not pin the exact installed child process and its panel parent.'
        }
        $proof.sessionPid = $child.Id
        $proof.sessionStartedAtUtc = $child.StartTime.ToUniversalTime().ToString('o')
        $proof.jobBeforeEnd = $ids

        $proof.stage = 'privacy'
        if ($Checkpoint) { & $Checkpoint 'ownedPrivacy' }
        Initialize-FreelyHostedScreenshotReader
        $proof.privacy = [ordered]@{ desktopMethod = 'bitBltClientArea'; status = 'failed' }
        $proof.privacy.before = [Freely.InstalledTests.HostedSetupScreenshot]::MeasurePrivacy($panel, $initial.Window)
        Invoke-FreelyHostedMeetingAction $Probe $initial 'enable-privacy' $proof
        $proof.privacy.enabledWarning = Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-privacy-on' $proof
        $proof.privacy.enabled = [Freely.InstalledTests.HostedSetupScreenshot]::MeasurePrivacy($panel, $initial.Window)
        Invoke-FreelyHostedMeetingAction $Probe $initial 'disable-privacy' $proof
        $proof.privacy.restoredWarning = Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-privacy-off' $proof
        $proof.privacy.restored = [Freely.InstalledTests.HostedSetupScreenshot]::MeasurePrivacy($panel, $initial.Window)
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $initial.Window -or $child.HasExited -or
            $job.ProcessIds() -notcontains $child.Id -or $job.ProcessIds() -notcontains $panel.Id) {
            throw 'The installed meeting lost its original window or session while switching privacy.'
        }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-recovering' $proof
        $proof.privacy.printWindowTransition = @(
            $proof.privacy.before.PrintWindowClient, $proof.privacy.enabled.PrintWindowClient,
            $proof.privacy.restored.PrintWindowClient
        ) -join '/'
        $proof.privacy.status = Confirm-FreelyHostedPrivacy $proof.privacy
        Write-Host "Installed privacy evidence: $($proof.privacy | ConvertTo-Json -Depth 4 -Compress)"

        if ($LiveTextSizeProbe) {
            $proof.stage = 'liveTextSize'
            if ($Checkpoint) { & $Checkpoint 'ownedLiveTextSize' }
            . (Join-Path $PSScriptRoot 'HostedLiveTextSize.ps1')
            $proof.liveTextSizeReport = Invoke-FreelyHostedLiveTextSize -Job $job -Initial $initial `
                -Executable $Executable -Directory $Directory -Probe $LiveTextSizeProbe
        }

        $proof.stage = 'revokeCloudAudio'
        if ($Checkpoint) { & $Checkpoint 'ownedRevokeCloudAudio' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'stop-cloud-audio' $proof
        Invoke-FreelyHostedMeetingAction $Probe $initial 'confirm-stop-cloud-audio' $proof
        Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-cloud-audio-stopped' $proof
        if ($child.HasExited -or $job.ProcessIds() -notcontains $child.Id) {
            throw 'The installed session process did not survive cloud audio revocation.'
        }
        $proof.cloudAudioRevocation = @{ acknowledged = $true; sessionPid = $child.Id }

        $proof.stage = 'nextAnswerLanguage'
        if ($Checkpoint) { & $Checkpoint 'ownedNextAnswerLanguage' }
        Assert-FreelyFixturePath $settingsPath
        $beforeLanguage = Get-Content -LiteralPath $settingsPath -Raw
        if ((Get-FileHash -LiteralPath $settingsPath -Algorithm SHA256).Hash.ToLowerInvariant() -cne $proof.settingsSha256) {
            throw 'The fixture settings changed before the hosted language control.'
        }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'expand-meeting' $proof
        $proof.stage = 'observeExpandedMeeting'
        if ($Checkpoint) { & $Checkpoint 'ownedObserveExpandedMeeting' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-expanded-meeting' $proof
        $proof.expandedPanelObserved = $true
        $proof.stage = 'chooseNextAnswerLanguage'
        if ($Checkpoint) { & $Checkpoint 'ownedChooseNextAnswerLanguage' }
        Invoke-FreelyHostedMeetingAction $Probe $initial 'meeting-preferences' $proof
        Invoke-FreelyHostedMeetingAction $Probe $initial 'choose-russian-next-meeting' $proof
        Invoke-FreelyHostedMeetingAction $Probe $initial 'observe-russian-next-meeting' $proof
        $updatedSettings = Confirm-FreelyHostedNextAnswerLanguage $settingsPath $beforeLanguage
        if ($child.HasExited -or $job.ProcessIds() -notcontains $child.Id) {
            throw 'The installed session process did not survive the next-meeting language change.'
        }
        $proof.answerLanguageChange = @{
            before = 'English'; after = 'Russian'; settingsSha256 = $updatedSettings
        }

        $proof.stage = 'end'
        if ($Checkpoint) { & $Checkpoint 'ownedEnd' }
        $panel.Refresh()
        if ($panel.HasExited -or $panel.MainWindowHandle -ne $initial.Window -or
            $job.ProcessIds() -notcontains $panel.Id -or !$panel.CloseMainWindow()) {
            throw 'Could not open the exact panel End confirmation.'
        }
        # A transcript makes Save and end the default, which opens a file
        # dialog. Choose Don't save so the end writes nothing.
        Invoke-FreelyHostedMeetingAction $Probe $initial 'choose-end-without-saving' $proof
        $endAction = [Diagnostics.Stopwatch]::StartNew()
        Invoke-FreelyHostedMeetingAction $Probe $initial 'confirm-end' $proof
        if (!$child.WaitForExit(15000) -or $child.ExitCode -ne 0) {
            throw 'End did not cleanly exit the exact installed session child.'
        }
        $proof.hostedEndActionToChildExitMs = $endAction.ElapsedMilliseconds
        if (!$panel.WaitForExit(15000) -or $panel.ExitCode -ne 0 -or
            !$owner.WaitForExit(15000) -or $owner.ExitCode -ne 0) {
            throw 'Close did not cleanly exit the original installed panel and resident owner after End.'
        }
        $proof.exitCodes = @{ session = $child.ExitCode; panel = $panel.ExitCode; owner = $owner.ExitCode }
        $wait = [Diagnostics.Stopwatch]::StartNew()
        while (@($job.ProcessIds()).Count -ne 0 -and $wait.ElapsedMilliseconds -lt 2000) {
            Start-Sleep -Milliseconds 20
        }
        $proof.jobAfterEnd = @($job.ProcessIds())
        if ($proof.jobAfterEnd.Count -ne 0) { throw 'The installed owned-meeting Job did not empty.' }

        $proof.stage = 'trace'
        if ($Checkpoint) { & $Checkpoint 'ownedTrace' }
        $proof.trace = Get-FreelyHostedMeetingTrace $traceDirectory $child.Id
        if ((Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash.ToLowerInvariant() -cne $ExeSha256 -or
            (Get-FileHash -LiteralPath $settingsPath -Algorithm SHA256).Hash.ToLowerInvariant() -cne $updatedSettings) {
            throw 'The installed executable or saved language settings changed during the remainder of the smoke.'
        }
        $proof.status = 'passed'
        $proof.stage = 'finished'
    }
    finally {
        try { $job.Stop() }
        finally {
            $job.Dispose()
            foreach ($process in $processes) { $process.Dispose() }
            $env:FREELY_SEPARATE_LOCAL_SESSION = $oldMode
            $env:FREELY_BENCHMARK_SCENE_DIR = $oldTrace
            Write-FreelyResidentEvidence $Report $proof
        }
    }
}
