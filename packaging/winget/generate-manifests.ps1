<#
.SYNOPSIS
    Generates Windows Package Manager (winget) v1.28.0 manifests for OpenMix Studio.

.DESCRIPTION
    Stamps version, GitHub Release MSI URL, and SHA-256 hash into the four
    winget multi-file manifests required by microsoft/winget-pkgs:
      - Gustitolito.OpenMix.yaml
      - Gustitolito.OpenMix.installer.yaml
      - Gustitolito.OpenMix.locale.en-US.yaml
      - Gustitolito.OpenMix.locale.pt-BR.yaml

.PARAMETER Version
    Release version (e.g. "1.0.0" or "v1.0.0"). Leading "v" is stripped.

.PARAMETER MsiUrl
    Direct HTTPS download URL for the x64 WiX MSI installer.

.PARAMETER MsiSha256
    64-character hexadecimal SHA-256 hash of the MSI file.

.PARAMETER OutDir
    Destination directory where the four YAML manifests will be written.

.PARAMETER ReleaseDate
    Optional ISO-8601 release date (YYYY-MM-DD). Defaults to current UTC date.

.EXAMPLE
    .\packaging\winget\generate-manifests.ps1 `
      -Version 1.0.0 `
      -MsiUrl "https://github.com/Gustitolito/openmix/releases/download/v1.0.0/openmix-v1.0.0-x86_64.msi" `
      -MsiSha256 "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF" `
      -OutDir ".\dist\winget\1.0.0"
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$MsiUrl,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$MsiSha256,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$OutDir,

    [Parameter(Mandatory = $false)]
    [ValidatePattern('^\d{4}-\d{2}-\d{2}$')]
    [string]$ReleaseDate = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$cleanVersion = $Version.Trim() -replace '^v', ''
if ($cleanVersion -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$') {
    throw "Invalid Version '$Version'. Expected semantic version such as '1.0.0'."
}

$cleanSha = $MsiSha256.Trim().ToUpperInvariant()
if ($cleanSha -notmatch '^[0-9A-F]{64}$') {
    throw "Invalid MsiSha256 '$MsiSha256'. Expected exactly 64 hexadecimal characters."
}

$cleanUrl = $MsiUrl.Trim()
if ($cleanUrl -notmatch '^https://') {
    throw "Invalid MsiUrl '$MsiUrl'. Expected an https:// URL."
}

$packageId = 'Gustitolito.OpenMix'
$releaseTag = "v$cleanVersion"

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$resolvedOutDir = (Resolve-Path -Path $OutDir).Path

function Write-Utf8NoBomLf {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string]$Text
    )
    $normalized = $Text -replace "`r`n", "`n"
    if (-not $normalized.EndsWith("`n")) {
        $normalized += "`n"
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($FilePath, $normalized, $utf8NoBom)
}

$versionManifest = @"
# Created using packaging/winget/generate-manifests.ps1
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.version.1.28.0.schema.json

PackageIdentifier: $packageId
PackageVersion: $cleanVersion
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.28.0
"@

$installerManifest = @"
# Created using packaging/winget/generate-manifests.ps1
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.installer.1.28.0.schema.json

PackageIdentifier: $packageId
PackageVersion: $cleanVersion
Platform:
  - Windows.Desktop
MinimumOSVersion: 10.0.19041.0
InstallerType: wix
Scope: machine
InstallModes:
  - interactive
  - silent
  - silentWithProgress
UpgradeBehavior: install
ReleaseDate: $ReleaseDate
Installers:
  - Architecture: x64
    InstallerUrl: $cleanUrl
    InstallerSha256: $cleanSha
ManifestType: installer
ManifestVersion: 1.28.0
"@

$localeEnManifest = @"
# Created using packaging/winget/generate-manifests.ps1
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.defaultLocale.1.28.0.schema.json

PackageIdentifier: $packageId
PackageVersion: $cleanVersion
PackageLocale: en-US
Publisher: OpenMix Contributors
PublisherUrl: https://github.com/Gustitolito/openmix
PublisherSupportUrl: https://github.com/Gustitolito/openmix/issues
PackageName: OpenMix Studio
PackageUrl: https://github.com/Gustitolito/openmix
License: Apache-2.0
LicenseUrl: https://github.com/Gustitolito/openmix/blob/main/LICENSE
ShortDescription: Open-source live video production switcher, audio mixer, and broadcast studio.
Description: >-
  OpenMix is a cross-platform live video production studio built in Rust with GPU-accelerated
  16:9 and 9:16 Dual-Canvas compositing, 8 overlays/stingers, MultiView 24, multi-bus audio
  mixing, Live Captions (Open GPU + CEA-608/708 + local STT), Voice-Activity Auto-Switching,
  built-in OMT transport, 4-camera Instant Replay, Live Show Rundown, Bitfocus Companion
  control, virtual camera output, ISO recording, SRT/RTMP streaming, and WebRTC guest calls
  (OpenMix Call).
Moniker: openmix
Tags:
  - broadcast
  - live-streaming
  - video-production
  - video-switcher
  - audio-mixer
  - rust
ReleaseNotesUrl: https://github.com/Gustitolito/openmix/releases/tag/$releaseTag
ManifestType: defaultLocale
ManifestVersion: 1.28.0
"@

$localePtManifest = @"
# Created using packaging/winget/generate-manifests.ps1
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.locale.1.28.0.schema.json

PackageIdentifier: $packageId
PackageVersion: $cleanVersion
PackageLocale: pt-BR
Publisher: OpenMix Contributors
PublisherUrl: https://github.com/Gustitolito/openmix
PublisherSupportUrl: https://github.com/Gustitolito/openmix/issues
PackageName: OpenMix Studio
PackageUrl: https://github.com/Gustitolito/openmix
License: Apache-2.0
LicenseUrl: https://github.com/Gustitolito/openmix/blob/main/LICENSE
ShortDescription: Estúdio de produção de vídeo ao vivo, switcher, mixer de áudio e transmissão de código aberto.
Description: >-
  O OpenMix é um estúdio multiplataforma de produção de vídeo ao vivo escrito em Rust com
  composição acelerada por GPU em Dual-Canvas (16:9 + 9:16), 8 overlays/stingers, MultiView 24,
  mixer de áudio multi-barramento, Legendas ao Vivo (Open GPU + CEA-608/708 + STT local),
  Troca Automática por Voz, transporte OMT nativo, Replay Instantâneo de 4 câmeras, Rundown ao
  vivo, integração Bitfocus Companion, câmera virtual, gravação ISO, transmissão SRT/RTMP e
  chamadas de convidados via WebRTC (OpenMix Call).
Tags:
  - broadcast
  - transmissao
  - producao-de-video
  - switcher
  - mixer-de-audio
  - rust
ReleaseNotesUrl: https://github.com/Gustitolito/openmix/releases/tag/$releaseTag
ManifestType: locale
ManifestVersion: 1.28.0
"@

$files = @(
    @{ Name = "$packageId.yaml"; Content = $versionManifest }
    @{ Name = "$packageId.installer.yaml"; Content = $installerManifest }
    @{ Name = "$packageId.locale.en-US.yaml"; Content = $localeEnManifest }
    @{ Name = "$packageId.locale.pt-BR.yaml"; Content = $localePtManifest }
)

foreach ($file in $files) {
    $destPath = Join-Path $resolvedOutDir $file.Name
    Write-Utf8NoBomLf -FilePath $destPath -Text $file.Content
    Write-Output "Generated $destPath"
}
