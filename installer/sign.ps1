# Authenticode-sign one file. Used by build-installer.ps1 for fieldlink.exe and by
# Inno Setup for the setup program and its uninstaller. Two ways:
#
#  -Thumbprint  a code-signing certificate in the Windows certificate store
#               (CurrentUser\My or LocalMachine\My). A certificate on a hardware
#               token works too: Windows asks for the token PIN itself.
#
#  -Metadata    Azure Artifact Signing (formerly Trusted Signing): a JSON file with
#               the account endpoint, account name and certificate profile (see
#               artifact-signing.sample.json). Needs the Artifact Signing Client
#               Tools (winget install -e --id Microsoft.Azure.ArtifactSigningClientTools)
#               and an Azure login with the "Artifact Signing Certificate Profile
#               Signer" role, e.g. `az login`, or AZURE_TENANT_ID / AZURE_CLIENT_ID /
#               AZURE_CLIENT_SECRET for a service principal. Override the tool
#               locations with -SignTool / -Dlib or FIELDLINK_SIGNTOOL / FIELDLINK_DLIB.
[CmdletBinding(DefaultParameterSetName = 'Cert')]
param(
    [Parameter(Mandatory)] [string] $File,
    [Parameter(Mandatory, ParameterSetName = 'Cert')] [string] $Thumbprint,
    [Parameter(Mandatory, ParameterSetName = 'Artifact')] [string] $Metadata,
    [Parameter(ParameterSetName = 'Artifact')] [string] $SignTool = $env:FIELDLINK_SIGNTOOL,
    [Parameter(ParameterSetName = 'Artifact')] [string] $Dlib = $env:FIELDLINK_DLIB,
    # Timestamping keeps the signature valid after the certificate expires (for
    # Artifact Signing certificates, after 3 days). Only the file's hash is sent.
    # Default: DigiCert for certificates, Microsoft's server for Artifact Signing.
    [string] $TimestampServer
)
$ErrorActionPreference = 'Stop'

function Show-Result($cert) {
    # 'Valid' needs a certificate that chains to a trusted root; a self-signed test
    # certificate still signs the file but reports another status.
    $check = Get-AuthenticodeSignature $File
    if (-not $check.SignerCertificate) { throw "$File is not signed after signing: $($check.StatusMessage)" }
    "signed $(Split-Path $File -Leaf): $($check.Status) ($($check.SignerCertificate.Subject))" +
        $(if ($check.TimeStamperCertificate) { ", timestamped" } else { "" })
}

if ($PSCmdlet.ParameterSetName -eq 'Cert') {
    if (-not $PSBoundParameters.ContainsKey('TimestampServer')) { $TimestampServer = 'http://timestamp.digicert.com' }
    $tp = ($Thumbprint -replace '[^0-9A-Fa-f]', '').ToUpper()
    $cert = @(Get-ChildItem Cert:\CurrentUser\My, Cert:\LocalMachine\My -CodeSigningCert -ErrorAction SilentlyContinue |
            Where-Object Thumbprint -eq $tp) | Select-Object -First 1
    if (-not $cert) { throw "No code-signing certificate with thumbprint $tp in CurrentUser\My or LocalMachine\My" }
    if (-not $cert.HasPrivateKey) { throw "Certificate $tp has no private key on this PC" }
    if ($cert.NotAfter -lt (Get-Date)) { throw "Certificate $tp expired on $($cert.NotAfter)" }

    $sigArgs = @{ FilePath = $File; Certificate = $cert; HashAlgorithm = 'SHA256' }
    if ($TimestampServer) { $sigArgs.TimestampServer = $TimestampServer }
    # The timestamp server is sometimes briefly unavailable: try a few times.
    for ($try = 1; ; $try++) {
        $sig = Set-AuthenticodeSignature @sigArgs
        if ($sig.SignerCertificate) { break }
        if ($try -ge 3) { throw "Signing $File failed: $($sig.StatusMessage)" }
        Start-Sleep -Seconds (2 * $try)
    }
    Show-Result
    return
}

# ---- Azure Artifact Signing ------------------------------------------------
if (-not $PSBoundParameters.ContainsKey('TimestampServer')) { $TimestampServer = 'http://timestamp.acs.microsoft.com' }
# Without a timestamp the signature dies with the 3-day certificate.
if (-not $TimestampServer) { throw "Artifact Signing needs a timestamp server" }

if (-not (Test-Path $Metadata)) { throw "Artifact Signing metadata file not found: $Metadata" }
$meta = Get-Content $Metadata -Raw | ConvertFrom-Json
foreach ($k in 'Endpoint', 'CodeSigningAccountName', 'CertificateProfileName') {
    if (-not $meta.$k -or "$($meta.$k)" -match '^<') { throw "${Metadata}: '$k' is missing or still the sample placeholder" }
}
if ($meta.Endpoint -notmatch '^https://[a-z0-9]+\.codesigning\.azure\.net/?$') {
    throw "${Metadata}: Endpoint '$($meta.Endpoint)' does not look like https://<region>.codesigning.azure.net (it must match the account's region)"
}

# The newest file matching $name under the given folders, preferring x64 builds.
function Find-Tool([string] $name, [string[]] $roots) {
    @(foreach ($r in $roots) { if ($r -and (Test-Path $r)) { Get-ChildItem $r -Recurse -Filter $name -ErrorAction SilentlyContinue } }) |
        Where-Object { $_.FullName -match '\\x64\\' } |
        Sort-Object { $_.VersionInfo.FileVersionRaw }, LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
}
$signingRoots = foreach ($r in $env:ProgramFiles, ${env:ProgramFiles(x86)}, "$env:LOCALAPPDATA\Microsoft", "$env:LOCALAPPDATA\Programs") {
    if ($r) { Get-ChildItem $r -Directory -ErrorAction SilentlyContinue | Where-Object Name -match 'Signing|Microsoft' | ForEach-Object FullName }
}
if (-not $SignTool) {
    # The client tools bring a SignTool new enough for the dlib; else the Windows SDK's.
    $SignTool = Find-Tool 'signtool.exe' (@($signingRoots) + "${env:ProgramFiles(x86)}\Windows Kits\10\bin")
}
if (-not $Dlib) { $Dlib = Find-Tool 'Azure.CodeSigning.Dlib.dll' $signingRoots }
$install = "install the Artifact Signing Client Tools: winget install -e --id Microsoft.Azure.ArtifactSigningClientTools"
if (-not $SignTool -or -not (Test-Path $SignTool)) { throw "signtool.exe not found; $install (or set FIELDLINK_SIGNTOOL)" }
if (-not $Dlib -or -not (Test-Path $Dlib)) { throw "Azure.CodeSigning.Dlib.dll not found; $install (or set FIELDLINK_DLIB)" }

$stArgs = @('sign', '/v', '/fd', 'SHA256', '/tr', $TimestampServer, '/td', 'SHA256', '/dlib', $Dlib, '/dmdf', (Resolve-Path $Metadata).Path, $File)
for ($try = 1; ; $try++) {
    $ErrorActionPreference = 'Continue'   # signtool writes progress to stderr
    $out = & $SignTool @stArgs 2>&1
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -eq 0) { break }
    if ($try -ge 3) {
        $out | ForEach-Object { "  $_" }
        throw ("signtool failed ($code) for $File. Check the Azure login (az login), the " +
            "'Artifact Signing Certificate Profile Signer' role, and that Endpoint matches the account region.")
    }
    Start-Sleep -Seconds (3 * $try)
}
Show-Result
