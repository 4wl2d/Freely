[CmdletBinding()]
param([switch]$IncludeActivationIdentity)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-SettingsRegistration {
    $evidence = [ordered]@{
        currentUserPackage = 'queryUnavailable'
        settingsApplication = 'notChecked'
        msSettingsProtocol = 'notChecked'
    }
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
        return $evidence
    }

    # The native launcher checks the same system-controlled image path.
    $settingsLocation = [IO.Path]::GetFullPath((Join-Path $env:SystemRoot 'ImmersiveControlPanel'))
    try {
        $packages = @(Get-AppxPackage -PackageTypeFilter Main -WarningAction SilentlyContinue |
            Where-Object {
                $_.InstallLocation -and
                [IO.Path]::GetFullPath($_.InstallLocation).TrimEnd('\', '/') -ieq $settingsLocation
            })
    }
    catch { return $evidence }
    if ($packages.Count -ne 1) {
        $evidence.currentUserPackage = if ($packages.Count -eq 0) { 'notFound' } else { 'ambiguous' }
        return $evidence
    }

    $evidence.currentUserPackage = 'matched'
    try {
        $manifest = Get-AppxPackageManifest -Package $packages[0].PackageFullName -WarningAction SilentlyContinue
        $applications = @($manifest.SelectNodes("/*[local-name()='Package']/*[local-name()='Applications']/*[local-name()='Application']"))
    }
    catch {
        $evidence.settingsApplication = 'manifestUnavailable'
        return $evidence
    }
    $settingsApp = @($applications | Where-Object {
        $_.GetAttribute('Executable') -ieq 'SystemSettings.exe' -and $_.GetAttribute('Id')
    })
    if ($settingsApp.Count -ne 1 -or
        !(Test-Path -LiteralPath (Join-Path $settingsLocation 'SystemSettings.exe') -PathType Leaf)) {
        $evidence.settingsApplication = if ($settingsApp.Count -gt 1) { 'ambiguous' } else { 'notFound' }
        return $evidence
    }

    $evidence.settingsApplication = 'matched'
    if ($IncludeActivationIdentity) {
        $family = $packages[0].PSObject.Properties['PackageFamilyName']
        if ($family -and $family.Value) {
            # Used only as captured input to the native probe. Never archived.
            $evidence.activationIdentity = [string]$family.Value + '!' + $settingsApp[0].GetAttribute('Id')
        }
    }
    $routes = @($applications | ForEach-Object {
        $_.SelectNodes("./*[local-name()='Extensions']/*[local-name()='Extension' and @Category='windows.protocol']/*[local-name()='Protocol' and @Name='ms-settings']")
    })
    if ($routes.Count -ne 1) {
        $evidence.msSettingsProtocol = if ($routes.Count -eq 0) { 'notDeclared' } else { 'ambiguous' }
        return $evidence
    }
    $extension = $routes[0].ParentNode
    $override = @($extension.Attributes | Where-Object { $_.LocalName -eq 'Executable' })
    if (![object]::ReferenceEquals($extension.ParentNode.ParentNode, $settingsApp[0]) -or
        $override.Count -gt 1 -or
        ($override.Count -eq 1 -and $override[0].Value -ine 'SystemSettings.exe')) {
        $evidence.msSettingsProtocol = 'differentHandler'
        return $evidence
    }
    $evidence.msSettingsProtocol = 'matchedDeclaration'
    return $evidence
}

Read-SettingsRegistration | ConvertTo-Json -Compress
