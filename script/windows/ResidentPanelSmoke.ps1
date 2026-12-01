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
    param($Job, [Diagnostics.Process]$Owner, [string]$Executable, [string]$Directory)

    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$Owner.HasExited -and $timer.Elapsed.TotalSeconds -lt 40) {
        $ids = $Job.ProcessIds()
        if ($ids.Length -eq 2 -and $ids -contains $Owner.Id) {
            $childId = $ids | Where-Object { $_ -ne $Owner.Id }
            $panel = $null
            $keepPanel = $false
            try {
                $panel = [Diagnostics.Process]::GetProcessById($childId)
                [void]$panel.Handle
                if ($panel.MainModule.FileName -eq $Executable -and $panel.MainWindowTitle -ceq 'Freely' -and
                    $panel.MainWindowHandle -ne [IntPtr]::Zero) {
                    $status = Get-FreelyResidentStatus $Executable $Directory
                    if ($status -and $status['mode'] -ceq 'inactive' -and !$status['active'] -and
                        !$status['ready'] -and $status['visible_windows'] -ge 1 -and
                        !$panel.HasExited -and $Job.ProcessIds() -contains $childId) {
                        $keepPanel = $true
                        return @{ Process = $panel; Status = $status }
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
    throw 'The installed resident preview did not show an owned native Freely window.'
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

function Close-FreelyResidentPanel {
    param($Job, [Diagnostics.Process]$Owner, [Diagnostics.Process]$Panel)

    $Panel.Refresh()
    if ($Owner.HasExited -or $Panel.HasExited -or $Job.ProcessIds() -notcontains $Panel.Id -or
        !$Panel.CloseMainWindow()) {
        throw 'Could not close the exact visible resident panel.'
    }
    if (!$Panel.WaitForExit(15000) -or $Panel.ExitCode -ne 0 -or
        !$Owner.WaitForExit(15000) -or $Owner.ExitCode -ne 0 -or $Job.ProcessIds().Length -ne 0) {
        throw 'Ordinary panel close did not exit both resident processes and empty the test Job.'
    }
}

function Invoke-FreelyResidentSmoke {
    param([string]$Executable, [string]$Directory, [string]$Report, [string]$Mode)

    if (!('Freely.InstalledTests.ResidentSmokeJob' -as [type])) {
        Add-Type -Path (Join-Path $PSScriptRoot 'ResidentSmokeJob.cs')
    }
    $preflight = Get-FreelyResidentStatus $Executable $Directory
    if (!$preflight -or $preflight['mode'] -cne 'inactive' -or $preflight['active'] -or
        $preflight['ready'] -or $preflight['visible_windows'] -ne 0) {
        throw 'Resident preview requires a disposable Windows profile with Freely closed and display sharing inactive.'
    }
    $rounds = @()
    $roundCount = if ($Mode -eq 'ManualHide') { 1 } else { 2 }
    for ($i = 0; $i -lt $roundCount; $i++) {
        $job = [Freely.InstalledTests.ResidentSmokeJob]::new()
        $owner = $null
        $initial = $null
        $replacement = $null
        $failure = $null
        try {
            $owner = $job.Start($Executable, '--resident-panel', $Directory)
            $initial = Wait-FreelyResidentPanel $job $owner $Executable $Directory
            $panel = $initial.Process
            $round = [ordered]@{
                ownerPid = $owner.Id
                initialPanelPid = $panel.Id
                initialVisibleWindows = $initial.Status['visible_windows']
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
            Close-FreelyResidentPanel $job $owner $panel
            $round.close = [ordered]@{ panelExitCode = 0; ownerExitCode = 0; remainingJobPids = @() }
            $rounds += $round
        }
        catch {
            $failure = $_
            throw
        }
        finally {
            try {
                $job.Stop()
            }
            catch {
                if (!$failure) { throw }
                Write-Warning "Resident test Job cleanup also failed. $($_.Exception.Message)"
            }
            finally {
                $job.Dispose()
                if ($replacement) { $replacement.Process.Dispose() }
                if ($initial) { $initial.Process.Dispose() }
                if ($owner) { $owner.Dispose() }
            }
        }
    }
    $stream = [IO.File]::Open($Report, [IO.FileMode]::CreateNew)
    try {
        $body = [ordered]@{ schemaVersion = 1; mode = $Mode; rounds = $rounds } | ConvertTo-Json -Depth 6
        $bytes = [Text.Encoding]::UTF8.GetBytes($body)
        $stream.Write($bytes, 0, $bytes.Length)
    }
    finally {
        $stream.Dispose()
    }
}
