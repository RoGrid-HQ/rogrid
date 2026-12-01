param(
    [string]$Version = $env:ROGRID_VERSION,
    [string]$InstallDir = $(if ($env:ROGRID_INSTALL_DIR) { $env:ROGRID_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "RoGrid\bin" })
)

$ErrorActionPreference = "Stop"
$Repo = "RoGrid-HQ/rogrid"

if (-not $Version) {
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "rogrid-installer" }
    if (-not $release.tag_name) {
        throw "Could not determine the latest RoGrid release version."
    }
    $Version = $release.tag_name.TrimStart("v")
} else {
    $Version = $Version.TrimStart("v")
}

$Asset = "rogrid-$Version-windows-x86_64.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/v$Version"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rogrid-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

try {
    $ZipPath = Join-Path $TempDir $Asset
    Write-Host "Downloading RoGrid v$Version (windows-x86_64)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $ZipPath

    $SumsPath = Join-Path $TempDir "SHA256SUMS.txt"
    try {
        Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath
        $expectedLine = Get-Content $SumsPath | Where-Object { $_ -match "\s+$([regex]::Escape($Asset))$" } | Select-Object -First 1
        if ($expectedLine) {
            $expectedHash = ($expectedLine -split "\s+")[0].ToLowerInvariant()
            $actualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -ne $expectedHash) {
                throw "SHA-256 checksum mismatch for $Asset (expected $expectedHash, got $actualHash)."
            }
        }
    } catch {
        if ($_.Exception.Message -like "SHA-256 checksum mismatch*") {
            throw
        }
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $InstallDir -Force

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathParts = @()
    if ($UserPath) {
        $PathParts = $UserPath.Split(";", [System.StringSplitOptions]::RemoveEmptyEntries)
    }
    if ($PathParts -notcontains $InstallDir) {
        $NewPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "Added $InstallDir to your user PATH."
    }

    $ExePath = Join-Path $InstallDir "rogrid.exe"
    Write-Host "Installed rogrid v$Version to $ExePath"
    Write-Host "Run 'rogrid --version' in a new terminal to verify."
} finally {
    Remove-Item -Recurse -Force $TempDir -ErrorAction SilentlyContinue
}
