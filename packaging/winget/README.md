# OpenMix Windows Package Manager (`winget`) Manifests

This directory contains the reproducible `winget` v1.28.0 manifest generator and reference templates for publishing **OpenMix Studio** (`Gustitolito.OpenMix`) to [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs).

## Files

- `generate-manifests.ps1` — PowerShell script that stamps release version, MSI URL, SHA-256 hash, and release date into valid `winget` v1.28.0 manifests (UTF-8 without BOM, LF line endings).
- `templates/` — Reference v1.28.0 manifests for `Gustitolito.OpenMix`:
  - `Gustitolito.OpenMix.yaml`
  - `Gustitolito.OpenMix.installer.yaml`
  - `Gustitolito.OpenMix.locale.en-US.yaml`
  - `Gustitolito.OpenMix.locale.pt-BR.yaml`

## Generating Manifests for a Release

After a GitHub Release finishes publishing `openmix-v<VERSION>-x86_64.msi` and `SHA256SUMS.txt`:

```powershell
$version = "1.0.0"
$msiUrl = "https://github.com/Gustitolito/openmix/releases/download/v$version/openmix-v$version-x86_64.msi"
$sha256 = "<64-CHAR-SHA256-FROM-SHA256SUMS.TXT>"

.\packaging\winget\generate-manifests.ps1 `
  -Version $version `
  -MsiUrl $msiUrl `
  -MsiSha256 $sha256 `
  -OutDir ".\manifests\g\Gustitolito\OpenMix\$version"
```

## Validating Locally

```powershell
winget validate --manifest ".\manifests\g\Gustitolito\OpenMix\$version"
```

To test a local install from the generated manifests (requires `LocalManifestFiles` enabled via `winget settings --enable LocalManifestFiles`):

```powershell
winget install --manifest ".\manifests\g\Gustitolito\OpenMix\$version"
```
