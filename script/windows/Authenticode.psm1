Set-StrictMode -Version Latest

function Get-FreelySignTool {
    $programFiles32 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $sdkBin = Join-Path $programFiles32 'Windows Kits/10/bin/10.0.26100.0'
    $hostArchitecture = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString().ToLowerInvariant()
    $tool = Join-Path $sdkBin "$hostArchitecture/signtool.exe"
    if (!(Test-Path -LiteralPath $tool -PathType Leaf)) {
        $tool = Join-Path $sdkBin 'x64/signtool.exe'
    }
    if (!(Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw 'The pinned Windows SDK does not contain SignTool'
    }
    $tool
}

function Assert-FreelySigningCertificate {
    param(
        [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Thumbprint,
        [Parameter(Mandatory)][ValidateSet('CurrentUser', 'LocalMachine')][string]$Store
    )

    $certificate = Get-Item -LiteralPath "Cert:\$Store\My\$Thumbprint" -ErrorAction Stop
    if (!$certificate.HasPrivateKey) {
        throw "Code signing certificate $Thumbprint in $Store\My does not have an accessible private key"
    }
}

function Get-FreelyAuthenticodeEvidence {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedThumbprint
    )

    $status = Get-AuthenticodeSignature -LiteralPath $Path
    if ($status.Status -ne 'Valid' -or $status.SignatureType -ne 'Authenticode') {
        throw "Windows did not trust the embedded Authenticode signature on $Path ($($status.Status))"
    }
    if (!$status.SignerCertificate -or $status.SignerCertificate.Thumbprint -ne $ExpectedThumbprint) {
        throw "Unexpected Authenticode signing certificate on $Path"
    }
    if (!$status.TimeStamperCertificate) {
        throw "Missing trusted Authenticode timestamp on $Path"
    }
    [ordered]@{
        signerCertificateThumbprint = $status.SignerCertificate.Thumbprint
        timestampCertificateThumbprint = $status.TimeStamperCertificate.Thumbprint
    }
}

function Set-FreelyAuthenticode {
    param(
        [Parameter(Mandatory)][string]$SignTool,
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Thumbprint,
        [Parameter(Mandatory)][ValidateSet('CurrentUser', 'LocalMachine')][string]$Store,
        [Parameter(Mandatory)][uri]$TimestampUrl
    )

    # /sha1 selects the certificate by thumbprint. The file and RFC 3161 digests are SHA-256.
    $signArguments = @('sign', '/s', 'My', '/sha1', $Thumbprint,
        '/fd', 'SHA256', '/tr', $TimestampUrl.AbsoluteUri, '/td', 'SHA256')
    if ($Store -eq 'LocalMachine') { $signArguments += '/sm' }
    & $SignTool @signArguments $Path | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "SignTool sign exited with $LASTEXITCODE for $Path"
    }
    & $SignTool verify /pa /all /tw /v $Path | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "SignTool verify exited with $LASTEXITCODE for $Path"
    }
    Get-FreelyAuthenticodeEvidence -Path $Path -ExpectedThumbprint $Thumbprint
}

Export-ModuleMember -Function Get-FreelySignTool, Assert-FreelySigningCertificate,
    Get-FreelyAuthenticodeEvidence, Set-FreelyAuthenticode
