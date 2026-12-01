[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.0.0',
    [string]$PackageDirectory,
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedSigningCertificateThumbprint,
    [switch]$VerifyHostedPanel,
    [ValidateSet('Startup', 'ManualHide')][string]$ResidentPanelCheck
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')

function Invoke-Installer {
    param([string]$Operation, [string]$Package, [string]$Log)

    $arguments = "$Operation ""$Package"" /qn /norestart /L*V ""$Log"""
    $installer = Join-Path $env:SystemRoot 'System32/msiexec.exe'
    $process = Start-Process -FilePath $installer -ArgumentList $arguments -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        throw "msiexec $Operation exited with $($process.ExitCode). See $Log."
    }
}

function Assert-DisplayShareShortcuts {
    param([string]$Executable)

    $programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::CommonPrograms)
    $shortcuts = [ordered]@{
        'Freely End Display Sharing' = '--end-display-share'
        'Freely Show' = '--show'
    }
    $shell = New-Object -ComObject WScript.Shell
    try {
        foreach ($name in $shortcuts.Keys) {
            $path = Join-Path $programs "$name.lnk"
            if (!(Test-Path -LiteralPath $path -PathType Leaf)) {
                throw "Missing installed Start menu shortcut: $name"
            }
            $link = $shell.CreateShortcut($path)
            try {
                $target = [Environment]::ExpandEnvironmentVariables($link.TargetPath)
                if ($target -ne $Executable -or $link.Arguments -cne $shortcuts[$name]) {
                    throw "Installed Start menu shortcut has the wrong target or argument: $name"
                }
            }
            finally {
                [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($link)
            }
        }
    }
    finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell)
    }
}

if (!$PackageDirectory) {
    $PackageDirectory = Join-Path $PSScriptRoot '../../dist'
}
$directory = (Resolve-Path -LiteralPath $PackageDirectory).Path
$name = "Freely-$Version-windows-$Architecture"
$package = (Resolve-Path -LiteralPath (Join-Path $directory "$name.msi")).Path
$msiHash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash.ToLowerInvariant()
$receipt = (Get-Content -LiteralPath "$package.sha256" -Raw).Trim()
if ($receipt -cne "$msiHash  $name.msi") {
    throw "MSI SHA-256 did not match $package.sha256"
}
$inventory = Get-Content -LiteralPath (Join-Path $directory "$name-components.json") -Raw | ConvertFrom-Json
if ($inventory.schemaVersion -ne 1 -or $inventory.architecture -ne $Architecture -or
    $inventory.package -cne "$name.msi") {
    throw 'Component inventory does not apply to this MSI'
}
$expectedSigner = @{}
if ($ExpectedSigningCertificateThumbprint) {
    Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
    $expectedSigner = @{ ExpectedThumbprint = $ExpectedSigningCertificateThumbprint }
    $msiSignature = Get-FreelyAuthenticodeEvidence @expectedSigner -Path $package
}
$evidence = (New-Item -ItemType Directory -Force -Path (Join-Path $directory 'install-smoke')).FullName
$report = Join-Path $evidence "freely-$Architecture-launch-$([guid]::NewGuid()).json"
$installedPath = Join-Path $env:ProgramFiles 'Freely'
if (Test-Path -LiteralPath $installedPath) {
    throw "Remove the existing installation from this test machine before running this smoke check: $installedPath"
}

Invoke-Installer -Operation /i -Package $package -Log (Join-Path $evidence 'install.log')
try {
    Assert-FreelyPayload -Directory $installedPath -Architecture $Architecture
    $installed = @(Get-FreelyPayloadInventory -Directory $installedPath)
    $differences = Compare-Object -ReferenceObject $inventory.files -DifferenceObject $installed -Property path, sha256
    if ($differences) {
        $differences | Format-Table | Out-String | Write-Host
        throw 'Installed files did not match the packaged inventory'
    }
    $app = Join-Path $installedPath 'freely-desktop.exe'
    Assert-DisplayShareShortcuts -Executable $app
    if ($ExpectedSigningCertificateThumbprint) {
        $exeSignature = Get-FreelyAuthenticodeEvidence @expectedSigner -Path $app
    }
    $originalPath = $env:PATH
    $ortOverride = $env:ORT_DYLIB_PATH
    $launches = @(@{
        Flag = '--smoke-test'; Report = $report
        Stdout = 'stdout.log'; Stderr = 'stderr.log'; Deadline = 30000
    })
    if ($VerifyHostedPanel) {
        $hostedReport = Join-Path $evidence "freely-$Architecture-hosted-panel-$([guid]::NewGuid()).json"
        $launches += @{
            Flag = '--hosted-panel-smoke-test'; Report = $hostedReport
            Stdout = 'hosted-panel.stdout.log'; Stderr = 'hosted-panel.stderr.log'; Deadline = 45000
        }
    }
    $readbackMethods = @('composedDesktop', 'windowReadback')
    try {
        $env:PATH = "$(Join-Path $env:SystemRoot 'System32');$env:SystemRoot"
        $env:ORT_DYLIB_PATH = $null
        foreach ($launch in $launches) {
            $start = @{
                FilePath = $app
                ArgumentList = "$($launch.Flag) ""$($launch.Report)"""
                WorkingDirectory = $evidence
                PassThru = $true
                RedirectStandardOutput = Join-Path $evidence $launch.Stdout
                RedirectStandardError = Join-Path $evidence $launch.Stderr
            }
            $process = Start-Process @start
            if (!$process.WaitForExit($launch.Deadline)) {
                $process.Kill($true)
                $process.WaitForExit()
                throw "Installed Freely $($launch.Flag) timed out"
            }
            if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $launch.Report -PathType Leaf)) {
                throw "Installed Freely $($launch.Flag) did not produce smoke evidence (exit $($process.ExitCode))."
            }
            $result = Get-Content -LiteralPath $launch.Report -Raw | ConvertFrom-Json
            if ($result.schemaVersion -ne 1 -or $result.architecture -ne $Architecture -or
                $result.rendered -isnot [bool] -or !$result.rendered -or
                $result.repainted -isnot [bool] -or !$result.repainted -or
                $result.firstFrameReadback -cnotin $readbackMethods -or
                $result.repaintReadback -cnotin $readbackMethods -or
                $result.onnxRuntimeLoaded -isnot [bool] -or !$result.onnxRuntimeLoaded) {
                throw "Installed Freely did not verify native rendering and ONNX Runtime. See $($launch.Report)."
            }
        }
        if ($ResidentPanelCheck) {
            . (Join-Path $PSScriptRoot 'ResidentPanelSmoke.ps1')
            $residentReport = Join-Path $evidence "freely-$Architecture-resident-panel-$([guid]::NewGuid()).json"
            Invoke-FreelyResidentSmoke -Executable $app -Directory $evidence -Report $residentReport -Mode $ResidentPanelCheck
        }
    }
    finally {
        $env:PATH = $originalPath
        $env:ORT_DYLIB_PATH = $ortOverride
    }

    $os = Get-CimInstance Win32_OperatingSystem
    $receipt = [ordered]@{
        package = "$name.msi"
        sha256 = $msiHash
        os = $os.Caption
        osVersion = $os.Version
        architecture = $Architecture
        launchReport = Split-Path -Leaf $report
        displayShareShortcutsVerified = $true
    }
    if ($VerifyHostedPanel) {
        $receipt.hostedPanelReport = Split-Path -Leaf $hostedReport
        Write-Host "Installed Freely private host proof: $hostedReport"
    }
    if ($ResidentPanelCheck) {
        $receipt.residentPanelCheck = $ResidentPanelCheck
        $receipt.residentPanelReport = Split-Path -Leaf $residentReport
        Write-Host "Installed Freely resident panel proof: $residentReport"
    }
    if ($ExpectedSigningCertificateThumbprint) {
        $receipt.authenticode = @{ executable = $exeSignature; installer = $msiSignature }
    }
    $receipt | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 (Join-Path $evidence 'run.json')
    Write-Host "Installed Freely startup proof: $report"
}
finally {
    Invoke-Installer -Operation /x -Package $package -Log (Join-Path $evidence 'uninstall.log')
}
