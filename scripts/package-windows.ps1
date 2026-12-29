$ErrorActionPreference = "Stop"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot

try {
    Write-Host "Compilazione release di editpdf-app..." -ForegroundColor Cyan
    cargo build --release -p editpdf-app
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release -p editpdf-app fallito (exit code $LASTEXITCODE)"
    }

    $DistDir = Join-Path $RepoRoot "dist"
    $StagingDir = Join-Path $DistDir "staging"
    $ZipPath = Join-Path $DistDir "EditPDF-v0.1.0-windows-x86_64.zip"
    $ExePath = Join-Path $RepoRoot "target\release\editpdf-app.exe"

    if (-not (Test-Path $ExePath)) {
        throw "Binario non trovato: $ExePath"
    }

    if (Test-Path $StagingDir) {
        Remove-Item -Path $StagingDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $StagingDir -Force | Out-Null

    Copy-Item -Path $ExePath -Destination $StagingDir -Force
    Copy-Item -Path (Join-Path $RepoRoot "README.md") -Destination $StagingDir -Force
    Copy-Item -Path (Join-Path $RepoRoot "ARCHITECTURE.md") -Destination $StagingDir -Force

    if (Test-Path $ZipPath) {
        Remove-Item -Path $ZipPath -Force
    }

    Write-Host "Creazione archivio ZIP..." -ForegroundColor Cyan
    Compress-Archive -Path (Join-Path $StagingDir "*") -DestinationPath $ZipPath -Force

    Remove-Item -Path $StagingDir -Recurse -Force

    $ZipInfo = Get-Item $ZipPath
    $SizeMB = [Math]::Round($ZipInfo.Length / 1MB, 2)
    Write-Host "Pacchetto creato: $($ZipInfo.FullName) ($SizeMB MB / $($ZipInfo.Length) byte)" -ForegroundColor Green
}
finally {
    Pop-Location
}
