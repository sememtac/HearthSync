# Signs a Windows file (exe, msi, installer) with Azure Artifact Signing: account Catmemes, certificate
# profile CatmemesPublic. It signs as whoever is logged in to Azure: GitHub's short-lived OIDC login in the
# release workflow, or `az login` on a developer's machine. No secrets live here.
#
#     powershell -File scripts/sign-windows.ps1 <file>
#
# Tauri calls it for every Windows binary it bundles (bundle.windows.signCommand).
param([Parameter(Mandatory = $true)][string]$File)
$ErrorActionPreference = 'Stop'

$clientVersion = '1.0.151'
$cache = if ($env:HEARTHSYNC_SIGNING_CACHE) { $env:HEARTHSYNC_SIGNING_CACHE } else { Join-Path $env:TEMP 'hearthsync-signing' }

# Microsoft's signtool plug-in for Artifact Signing, from NuGet (Microsoft-signed package).
$dlib = Join-Path $cache "client-$clientVersion\bin\x64\Azure.CodeSigning.Dlib.dll"
if (-not (Test-Path $dlib)) {
    New-Item -ItemType Directory -Force $cache | Out-Null
    $zip = Join-Path $cache "client-$clientVersion.zip"
    Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/$clientVersion/microsoft.artifactsigning.client.$clientVersion.nupkg" -OutFile $zip
    Expand-Archive $zip (Join-Path $cache "client-$clientVersion") -Force
}

$signtool = $env:SIGNTOOL_PATH
if (-not $signtool) {
    $kits = @("${env:ProgramFiles(x86)}\Windows Kits\10\bin", 'E:\Dev\Windows Kits\10\bin')
    $signtool = Get-ChildItem $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $signtool) { throw 'signtool.exe not found; install the Windows SDK or set SIGNTOOL_PATH' }

$metadata = Join-Path $cache 'metadata.json'
@{
    Endpoint               = 'https://wus2.codesigning.azure.net/'
    CodeSigningAccountName = 'Catmemes'
    CertificateProfileName = 'CatmemesPublic'
    ExcludeCredentials     = @('ManagedIdentityCredential', 'WorkloadIdentityCredential', 'SharedTokenCacheCredential',
        'VisualStudioCredential', 'VisualStudioCodeCredential', 'AzurePowerShellCredential',
        'AzureDeveloperCliCredential', 'InteractiveBrowserCredential')
} | ConvertTo-Json | Set-Content $metadata -Encoding ascii

& $signtool sign /v /fd SHA256 /tr 'http://timestamp.acs.microsoft.com' /td SHA256 /d 'HearthSync' /dlib $dlib /dmdf $metadata $File
if ($LASTEXITCODE -ne 0) { throw "signtool failed ($LASTEXITCODE) for $File" }
