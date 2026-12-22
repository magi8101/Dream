# Dream Installer for Windows x64 (PowerShell 5.1+ & PowerShell 7+)
# Usage:
#   irm https://magi8101.github.io/Dream/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://magi8101.github.io/Dream/install.ps1))) -Version v0.5.1
#   & ([scriptblock]::Create((irm https://magi8101.github.io/Dream/install.ps1))) -Uninstall

param(
    [string]$Version = $env:DREAM_VERSION,
    [string]$InstallDir = $(if ($env:DREAM_INSTALL_DIR) { $env:DREAM_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\Dream" }),
    [switch]$NoModifyPath,
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = "magi8101/Dream"
$ExePath = Join-Path $InstallDir "dream.exe"

if ($Uninstall) {
    if (Test-Path $ExePath) {
        try { & $ExePath --uninstall-desktop | Out-Null } catch {}
        Remove-Item -Force $ExePath
        Write-Host "Removed $ExePath"
    }
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath) {
        $parts = $userPath -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ine $InstallDir.TrimEnd('\')) }
        [Environment]::SetEnvironmentVariable("Path", ($parts -join ';'), "User")
        Write-Host "Removed $InstallDir from User PATH"
    }
    exit 0
}

if (-not $Version) {
    Write-Host "Resolving latest Dream release..."
    $req = [System.Net.HttpWebRequest]::Create("https://github.com/$Repo/releases/latest")
    $req.AllowAutoRedirect = $true
    $resp = $req.GetResponse()
    $finalUri = $resp.ResponseUri.AbsoluteUri
    $resp.Close()
    $Version = ($finalUri.TrimEnd('/') -split '/')[-1]
    if ($Version -notmatch '^v\d+\.\d+\.\d+') {
        throw "Failed to resolve latest Dream release tag (got '$Version')."
    }
}

$Asset = "dream-$Version-x86_64-windows.exe"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("dream-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $TmpBin = Join-Path $TmpDir $Asset
    $TmpSums = Join-Path $TmpDir "SHA256SUMS.txt"

    Write-Host "Downloading $Asset..."
    Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $TmpBin -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $TmpSums -UseBasicParsing

    $expected = $null
    foreach ($line in (Get-Content $TmpSums)) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $Asset) {
                $expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $expected) {
        throw "$Asset not found in SHA256SUMS.txt"
    }

    $actual = (Get-FileHash -Path $TmpBin -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA-256 mismatch!`n  expected: $expected`n  actual:   $actual"
    }
    Write-Host "Verified SHA-256: $actual"

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $OldExe = "$ExePath.old"
    if (Test-Path $OldExe) { Remove-Item -Force $OldExe -ErrorAction SilentlyContinue }
    if (Test-Path $ExePath) {
        try {
            Move-Item -Force $ExePath $OldExe
        } catch {
            throw "Close any running Dream window first, then re-run the installer."
        }
    }
    Move-Item -Force $TmpBin $ExePath
    if (Test-Path $OldExe) { Remove-Item -Force $OldExe -ErrorAction SilentlyContinue }
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}

if (-not $NoModifyPath) {
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if ($userPath) { $entries = $userPath -split ';' | Where-Object { $_ } }
    $normalizedTarget = $InstallDir.TrimEnd('\')
    $alreadyPresent = $entries | Where-Object { $_.TrimEnd('\') -ieq $normalizedTarget }
    if (-not $alreadyPresent) {
        $newUserPath = if ($entries.Count -gt 0) { ($entries + $InstallDir) -join ';' } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")
        Write-Host "Added $InstallDir to User PATH"
    }
    if (($env:Path -split ';') -notcontains $InstallDir) {
        $env:Path = "$InstallDir;$env:Path"
    }
}

Write-Host ""
try { & $ExePath --install-desktop | Out-Null } catch {}
Write-Host "Installed Dream to $ExePath"
& $ExePath --version
Write-Host ""
Write-Host "Run anywhere (works immediately in this window and all new terminals):"
Write-Host "  dream .            # Open desktop IDE"
Write-Host "  dream -nw README   # Open terminal editor"
Write-Host "  dream --update     # Self-update the unified binary anytime"
