# Build the release exe and the Windows installer (dist\FieldLink-Setup-<version>.exe).
# Needs Rust (GNU toolchain with MSYS2 windres) and Inno Setup 6.
#
# Code signing (optional, one of):
#  -CertThumbprint (or FIELDLINK_SIGN_CERT): a code-signing certificate in the
#      Windows certificate store.
#  -ArtifactSigningMetadata (or FIELDLINK_ARTIFACT_SIGNING_METADATA): a JSON file
#      for Azure Artifact Signing (formerly Trusted Signing), see
#      artifact-signing.sample.json and sign.ps1 for what it needs.
# Then fieldlink.exe, the setup program and its uninstaller are all signed.
# Without either the installer is built unsigned.
param(
    [string] $CertThumbprint = $env:FIELDLINK_SIGN_CERT,
    [string] $ArtifactSigningMetadata = $env:FIELDLINK_ARTIFACT_SIGNING_METADATA,
    # Empty: the default of the signing method (see sign.ps1).
    [string] $TimestampServer = $env:FIELDLINK_TIMESTAMP_URL
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$signScript = Join-Path $PSScriptRoot 'sign.ps1'

if ($CertThumbprint -and $ArtifactSigningMetadata) {
    throw "Give either a certificate thumbprint or Artifact Signing metadata, not both"
}
# Arguments for sign.ps1 (besides -File), as text so Inno Setup can run it too;
# $q is Inno Setup's quote character.
$signArgs = $null
if ($CertThumbprint) {
    $signArgs = "-Thumbprint " + ($CertThumbprint -replace '[^0-9A-Fa-f]', '')
} elseif ($ArtifactSigningMetadata) {
    if (-not (Test-Path $ArtifactSigningMetadata)) { throw "Artifact Signing metadata file not found: $ArtifactSigningMetadata" }
    $ArtifactSigningMetadata = (Resolve-Path $ArtifactSigningMetadata).Path
    $signArgs = "-Metadata `$q$ArtifactSigningMetadata`$q"
}
if ($signArgs -and $TimestampServer) { $signArgs += " -TimestampServer `$q$TimestampServer`$q" }

# Run sign.ps1 here with the same arguments Inno Setup gets.
function Invoke-Sign([string] $file) {
    $a = @{ File = $file }
    if ($CertThumbprint) { $a.Thumbprint = $CertThumbprint } else { $a.Metadata = $ArtifactSigningMetadata }
    if ($TimestampServer) { $a.TimestampServer = $TimestampServer }
    & $signScript @a
}

Push-Location $root
try {
    # cargo reports progress on stderr; with "Stop" Windows PowerShell 5.1 would treat
    # that as an error when output is redirected, so native calls run with "Continue".
    $ErrorActionPreference = 'Continue'
    cargo build --release -p fieldlink-ide
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    # Package a copy: cargo's fieldlink.exe is a hard link to its own build output,
    # so signing it in place would also change cargo's copy.
    $stage = "$root\target\installer-staging"
    New-Item -ItemType Directory -Force $stage | Out-Null
    $exe = "$stage\fieldlink.exe"
    Copy-Item "$root\target\release\fieldlink.exe" $exe -Force
    if ($signArgs) {
        Invoke-Sign $exe
    } else {
        "No signing certificate or Artifact Signing metadata given: building an unsigned installer."
    }

    # The icon build.rs generated for the exe, reused for the setup program.
    $icon = Get-ChildItem "$root\target\release\build" -Recurse -Filter fieldlink.ico -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1

    $iscc = @(
        (Get-Command iscc.exe -ErrorAction SilentlyContinue | ForEach-Object Source),
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $iscc) { throw "Inno Setup 6 not found (winget install JRSoftware.InnoSetup)" }

    $isccArgs = @('/Q', "/DExeFile=$exe")
    if ($icon) { $isccArgs += "/DIconFile=$($icon.FullName)" }
    if ($signArgs) {
        # Inno Setup runs this for the setup program and the uninstaller; $f is the
        # file (already quoted).
        $cmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `$q$signScript`$q $signArgs -File `$f"
        $isccArgs += "/Sfieldlinksign=$cmd", '/DSign'
    }
    $isccArgs += "$PSScriptRoot\fieldlink.iss"
    & $iscc @isccArgs
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed" }

    Get-ChildItem "$root\dist\FieldLink-Setup-*.exe" | Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 | ForEach-Object {
            "Installer: $($_.FullName) ($([math]::Round($_.Length / 1MB, 1)) MB)"
            $s = Get-AuthenticodeSignature $_.FullName
            "Signature: $($s.Status)" + $(if ($s.SignerCertificate) { " - $($s.SignerCertificate.Subject)" } else { "" })
        }
}
finally {
    Pop-Location
}
