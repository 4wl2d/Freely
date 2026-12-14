Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Only the disposable hosted checks impose installer timeouts. The signed QA
# entry point waits for the full installer process tree on the operator's PC.
function Invoke-FreelyHostedMsi {
    param(
        [Parameter(Mandatory)][ValidateSet('/i', '/x')][string]$Operation,
        [Parameter(Mandatory)][string]$Target,
        [Parameter(Mandatory)][string]$Log,
        [int]$TimeoutMs = 90000,
        [int]$StopWaitMs = 2000
    )

    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'))
    $start.UseShellExecute = $false
    foreach ($argument in @($Operation, $Target, '/qn', '/norestart', '/L*V', $Log)) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (!$process.WaitForExit($TimeoutMs)) {
            if (!$process.HasExited) { $process.Kill(); [void]$process.WaitForExit($StopWaitMs) }
            throw "Hosted msiexec $Operation timed out with unknown installer state. See $Log."
        }
        if ($process.ExitCode -ne 0) {
            throw "Hosted msiexec $Operation exited with $($process.ExitCode). See $Log."
        }
    }
    finally { $process.Dispose() }
}

function Invoke-FreelyInstalledRenderCheck {
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string]$Directory,
        [Parameter(Mandatory)][string]$Architecture,
        [Parameter(Mandatory)][hashtable]$Launch,
        [switch]$Hosted
    )

    $start = @{
        FilePath = $Executable
        ArgumentList = "$($Launch.Flag) ""$($Launch.Report)"""
        WorkingDirectory = $Directory
        PassThru = $true
        RedirectStandardOutput = Join-Path $Directory $Launch.Stdout
        RedirectStandardError = Join-Path $Directory $Launch.Stderr
    }
    $process = Start-Process @start
    try {
        if (!$process.WaitForExit($Launch.Deadline)) {
            if ($Hosted) {
                # The hosted supervisor owns the process tree through its Job.
                if (!$process.HasExited) { $process.Kill(); [void]$process.WaitForExit(2000) }
            }
            else {
                $process.Kill($true)
                $process.WaitForExit()
            }
            throw "Installed Freely $($Launch.Flag) timed out"
        }
        if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $Launch.Report -PathType Leaf)) {
            throw "Installed Freely $($Launch.Flag) did not produce smoke evidence (exit $($process.ExitCode))."
        }
    }
    finally { $process.Dispose() }

    Assert-FreelyRenderReport -Report $Launch.Report -Architecture $Architecture
}

function Assert-FreelyRenderReport {
    param(
        [Parameter(Mandatory)][string]$Report,
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture
    )

    $readbackMethods = @('composedDesktop', 'windowReadback')
    $result = Get-Content -LiteralPath $Report -Raw | ConvertFrom-Json -AsHashtable -NoEnumerate
    if ($result -isnot [Collections.IDictionary] -or
        ($result.schemaVersion -isnot [int] -and $result.schemaVersion -isnot [long]) -or $result.schemaVersion -ne 1 -or
        $result.architecture -isnot [string] -or $result.architecture -ne $Architecture -or
        $result.rendered -isnot [bool] -or !$result.rendered -or
        $result.repainted -isnot [bool] -or !$result.repainted -or
        $result.firstFrameReadback -isnot [string] -or $result.firstFrameReadback -cnotin $readbackMethods -or
        $result.repaintReadback -isnot [string] -or $result.repaintReadback -cnotin $readbackMethods -or
        $result.onnxRuntimeLoaded -isnot [bool] -or !$result.onnxRuntimeLoaded) {
        throw "Installed Freely did not verify native rendering and ONNX Runtime. See $Report."
    }
}

Export-ModuleMember -Function Invoke-FreelyHostedMsi, Invoke-FreelyInstalledRenderCheck, Assert-FreelyRenderReport
