param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

$CargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    throw "Could not parse package version from Cargo.toml"
}

if (-not $SkipBuild) {
    Write-Host "Building release binary for v$Version..."
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed"
    }
}

$ExePath = Join-Path $RepoRoot "target\release\egui-low-latency-mic-effects.exe"
$TestAudioDir = Join-Path $RepoRoot "tests\audio"
if (-not (Test-Path $ExePath)) { throw "Missing release binary: $ExePath" }
if (-not (Test-Path $TestAudioDir)) { throw "Missing test audio directory: $TestAudioDir" }

$DistDir = Join-Path $RepoRoot "dist"
$StageName = "egui-low-latency-mic-effects-v$Version-windows-x64"
$StageDir = Join-Path $DistDir $StageName
$ZipPath = Join-Path $DistDir "$StageName.zip"

if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }

New-Item -ItemType Directory -Force -Path (Join-Path $StageDir "tests\audio") | Out-Null
Copy-Item $ExePath (Join-Path $StageDir "egui-low-latency-mic-effects.exe")
Copy-Item (Join-Path $TestAudioDir "*.wav") (Join-Path $StageDir "tests\audio\")
Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE")
Copy-Item (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") (Join-Path $StageDir "THIRD_PARTY_NOTICES.md")
Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $StageDir "README.md")

Compress-Archive -Path (Join-Path $StageDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal
Write-Host "Packaged release archive: $ZipPath"
