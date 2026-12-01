function Assert-FreelyUpgradeProfile {
    param([string]$ComputerName, [string]$Sid)

    if ([Environment]::MachineName -ne $ComputerName) {
        throw 'The current machine does not match the designated Windows upgrade QA machine.'
    }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        if ($identity.Name -ne "$ComputerName\FreelyUpgradeQA" -or $identity.User.Value -ne $Sid) {
            throw 'Sign in to the dedicated local FreelyUpgradeQA account before running the upgrade test.'
        }
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            throw 'Run the signed MSI upgrade test from an elevated shell in the QA account.'
        }
    }
    finally {
        $identity.Dispose()
    }
    $profile = @(Get-CimInstance Win32_UserProfile -Filter "SID='$Sid'")
    $localData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ($profile.Count -ne 1 -or $profile[0].Special -or !$profile[0].Loaded -or !$localData -or
        $localData -ne (Join-Path $profile[0].LocalPath 'AppData/Local')) {
        throw 'The Windows Local AppData known folder is outside the loaded dedicated QA profile.'
    }
    Assert-FreelyFixturePath $localData
    Join-Path $localData 'Freely'
}

function Assert-FreelyFixturePath {
    param([string]$Path)

    $item = Get-Item -LiteralPath $Path -Force
    while ($item) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Upgrade QA paths cannot contain reparse points ($($item.FullName))."
        }
        $item = if ($item -is [IO.DirectoryInfo]) { $item.Parent } else { $item.Directory }
    }
}

function Invoke-FreelyMsiMember {
    param($Target, [string]$Name, [Reflection.BindingFlags]$Access, [object[]]$Arguments)

    ,($Target.GetType().InvokeMember($Name, $Access, $null, $Target, $Arguments))
}

function Get-FreelyMsiIdentity {
    param($Installer, [string]$Path, [string]$Architecture)

    $database = Invoke-FreelyMsiMember $Installer OpenDatabase InvokeMethod @($Path, 0)
    try {
        $sql = 'SELECT `Property`, `Value` FROM `Property`'
        $view = Invoke-FreelyMsiMember $database OpenView InvokeMethod @($sql)
        try {
            $null = Invoke-FreelyMsiMember $view Execute InvokeMethod @()
            $properties = @{}
            while ($record = Invoke-FreelyMsiMember $view Fetch InvokeMethod @()) {
                try {
                    $key = Invoke-FreelyMsiMember $record StringData GetProperty @(1)
                    $properties[$key] = Invoke-FreelyMsiMember $record StringData GetProperty @(2)
                }
                finally {
                    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($record)
                }
            }
        }
        finally {
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
        }
        $summary = Invoke-FreelyMsiMember $database SummaryInformation GetProperty @(0)
        try {
            $template = Invoke-FreelyMsiMember $summary Property GetProperty @(7)
        }
        finally {
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($summary)
        }
    }
    finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($database)
    }
    $version = $properties['ProductVersion']
    $parsedVersion = $null
    if ($properties['ProductName'] -cne 'Freely' -or $properties['ALLUSERS'] -cne '1' -or
        $properties['UpgradeCode'] -ne '{FCBC13A3-9C96-4F37-99A9-19DE82CC36CE}' -or
        $properties['ProductCode'] -notmatch '^\{[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\}$' -or
        $template -notmatch "^$Architecture;" -or $version -notmatch '^\d+\.\d+\.\d+$' -or
        ![version]::TryParse($version, [ref]$parsedVersion) -or $parsedVersion.Major -gt 255 -or
        $parsedVersion.Minor -gt 255 -or $parsedVersion.Build -gt 65535) {
        throw "MSI identity does not match the per-machine Freely $Architecture product family ($Path)."
    }
    [ordered]@{ productCode = $properties['ProductCode']; version = $version; template = $template }
}

function Get-FreelyUpgradeRegistrations {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $registered = Invoke-FreelyMsiMember $installer RelatedProducts GetProperty @('{FCBC13A3-9C96-4F37-99A9-19DE82CC36CE}')
        try {
            $count = Invoke-FreelyMsiMember $registered Count GetProperty @()
            for ($i = 0; $i -lt $count; $i++) {
                Invoke-FreelyMsiMember $registered Item GetProperty @($i)
            }
        }
        finally {
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($registered)
        }
    }
    finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer)
    }
}

function Assert-FreelyUpgradeRegistration {
    param([string]$ExpectedProductCode)

    $registered = @(Get-FreelyUpgradeRegistrations)
    if ((!$ExpectedProductCode -and $registered.Count -ne 0) -or
        ($ExpectedProductCode -and ($registered.Count -ne 1 -or $registered[0] -ne $ExpectedProductCode))) {
        throw 'Windows Installer registration does not match the expected Freely product transition.'
    }
}

function New-FreelyUpgradeRun {
    param(
        [string]$ComputerName, [string]$Sid, [string]$Architecture, [string]$Version, [string]$CandidateMsi,
        [string]$PreviousMsi, [string]$PreviousVersion, [string]$PreviousMsiSha256, [string]$PreviousExeSha256,
        [string]$PreviousSigner
    )

    $profileRoot = Assert-FreelyUpgradeProfile $ComputerName $Sid
    if (Test-Path -LiteralPath $profileRoot) { throw 'The upgrade QA profile already contains Freely data.' }
    if (Get-Process -Name freely-desktop -ErrorAction SilentlyContinue) { throw 'Freely is already running.' }
    if ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne $Architecture -or
        [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString() -ne $Architecture) {
        throw 'Run the upgrade check in native PowerShell on the matching Windows architecture.'
    }
    $previous = (Resolve-Path -LiteralPath $PreviousMsi).Path
    $hash = (Get-FileHash -LiteralPath $previous -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -ne $PreviousMsiSha256) { throw 'The prior MSI did not match its expected SHA-256.' }
    $signer = Get-FreelyAuthenticodeEvidence -Path $previous -ExpectedThumbprint $PreviousSigner
    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $before = Get-FreelyMsiIdentity $installer $previous $Architecture
        $after = Get-FreelyMsiIdentity $installer $CandidateMsi $Architecture
    }
    finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer)
    }
    if ($before.version -cne $PreviousVersion -or $after.version -cne $Version -or
        [version]$before.version -ge [version]$after.version -or $before.productCode -eq $after.productCode) {
        throw 'The prior MSI must have its expected, strictly lower ProductVersion and a different ProductCode.'
    }
    Assert-FreelyUpgradeRegistration
    @{
        previousMsi = $previous
        previousMsiSha256 = $hash
        previousSigner = $signer
        before = $before
        after = $after
        previousExeSha256 = $PreviousExeSha256.ToLowerInvariant()
        previousExeSigner = $PreviousSigner
        architecture = $Architecture
        profileRoot = $profileRoot
        computerName = $ComputerName
        sid = $Sid
    }
}

function Get-FreelyFixtureHash {
    param([string]$Path)

    Assert-FreelyFixturePath $Path
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function New-FreelyFixtureFile {
    param([string]$Path, [string]$Contents)

    Assert-FreelyFixturePath (Split-Path -Parent $Path)
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew)
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Contents)
        $stream.Write($bytes, 0, $bytes.Length)
    }
    finally {
        $stream.Dispose()
    }
    Get-FreelyFixtureHash $Path
}

function New-FreelyUpgradeFixtures {
    param($Run, [string]$Executable, [string]$CandidateExeSha256)

    $actual = Get-FreelyFixtureHash $Executable
    $expectedMachine = if ($Run.architecture -eq 'arm64') { 0xAA64 } else { 0x8664 }
    if ($actual -ne $Run.previousExeSha256 -or $actual -eq $CandidateExeSha256 -or
        (Get-PeMachine (Get-Item -LiteralPath $Executable)) -ne $expectedMachine) {
        throw 'The prior installed executable must match its pinned SHA-256 and differ from the candidate.'
    }
    $null = Get-FreelyAuthenticodeEvidence -Path $Executable -ExpectedThumbprint $Run.previousExeSigner
    $confirmation = Read-Host 'Open the prior Freely from Start, switch the setup interface to Russian, close Freely, then enter ready'
    if ($confirmation -cne 'ready' -or (Get-Process -Name freely-desktop -ErrorAction SilentlyContinue)) {
        throw 'The prior Freely must be closed after saving its QA setting.'
    }
    $root = Assert-FreelyUpgradeProfile $Run.computerName $Run.sid
    if ($root -ne $Run.profileRoot) { throw 'The local QA profile changed after entering the prior setting.' }
    $settingsPath = Join-Path $root 'Desktop/settings.json'
    $settingsHash = Get-FreelyFixtureHash $settingsPath
    $settings = Get-Content -LiteralPath $settingsPath -Raw | ConvertFrom-Json -AsHashtable
    if ($settings['format'] -cne 'freely-desktop' -or $settings['schemaVersion'] -ne 1 -or
        $settings['interfaceLanguage'] -cne 'ru') {
        throw 'The prior installed application did not write the expected v1 QA settings.'
    }
    $exportPath = Join-Path $root 'Desktop/freely-upgrade-synthetic-transcript.md'
    $legacyPath = Join-Path $root 'preferences.json'
    @{
        settingsPath = $settingsPath
        settingsHash = $settingsHash
        exportPath = $exportPath
        exportHash = New-FreelyFixtureFile $exportPath "# Synthetic transcript fixture`n`n[00:00] QA fixture text.`n"
        legacyPath = $legacyPath
        legacyHash = New-FreelyFixtureFile $legacyPath '{"qaFixture":"legacy settings must remain untouched"}'
    }
}

function Assert-FreelyUpgradeFixtures {
    param($Fixtures, [switch]$AfterExplicitCleanup)

    if ($AfterExplicitCleanup) {
        if (Test-Path -LiteralPath $Fixtures.settingsPath) { throw 'Explicit cleanup left the v1 QA settings file.' }
    }
    elseif ((Get-FreelyFixtureHash $Fixtures.settingsPath) -ne $Fixtures.settingsHash) {
        throw 'The installer changed or removed the prior v1 Desktop settings.'
    }
    if ((Get-FreelyFixtureHash $Fixtures.exportPath) -ne $Fixtures.exportHash -or
        (Get-FreelyFixtureHash $Fixtures.legacyPath) -ne $Fixtures.legacyHash) {
        throw 'The synthetic transcript or legacy settings fixture was changed or removed.'
    }
}

function Clear-FreelyUpgradeFixtures {
    param($Run, $Fixtures, [string]$Executable, [string]$CandidateExeSha256, [string]$Evidence)

    Assert-FreelyUpgradeFixtures $Fixtures
    if ((Get-FreelyFixtureHash $Executable) -ne $CandidateExeSha256) {
        throw 'The reinstalled executable did not match the candidate.'
    }
    $confirmation = Read-Host 'Open reinstalled Freely from Start, verify the Russian setup heading and the English language button, close Freely, then enter ready'
    $root = Assert-FreelyUpgradeProfile $Run.computerName $Run.sid
    if ($confirmation -cne 'ready' -or $root -ne $Run.profileRoot -or
        (Get-Process -Name freely-desktop -ErrorAction SilentlyContinue)) {
        throw 'The original QA profile must still be active and Freely must be closed before explicit cleanup.'
    }
    Assert-FreelyUpgradeFixtures $Fixtures
    $process = Start-Process -FilePath $Executable -ArgumentList '--clear-desktop-data' -WorkingDirectory $Evidence `
        -RedirectStandardOutput (Join-Path $Evidence 'clear-data.stdout.log') `
        -RedirectStandardError (Join-Path $Evidence 'clear-data.stderr.log') -PassThru
    try {
        if (!$process.WaitForExit(15000)) {
            $process.Kill()
            $process.WaitForExit()
            throw 'The installed explicit data cleanup command timed out.'
        }
        if ($process.ExitCode -ne 0) { throw "The installed explicit data cleanup command exited with $($process.ExitCode)." }
    }
    finally {
        $process.Dispose()
    }
    Assert-FreelyUpgradeFixtures $Fixtures -AfterExplicitCleanup
}
