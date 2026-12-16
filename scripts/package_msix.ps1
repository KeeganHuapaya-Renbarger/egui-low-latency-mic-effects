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

$MakeAppx = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\makeappx.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending |
    Select-Object -First 1
if (-not $MakeAppx) {
    throw "Could not locate makeappx.exe under C:\Program Files (x86)\Windows Kits\10\bin\*\x64\"
}

$DistDir = Join-Path $RepoRoot "dist"
$StageDir = Join-Path $DistDir "msix-staging"
$MsixPath = Join-Path $DistDir "egui-low-latency-mic-effects-v$Version-x64.msix"

if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
if (Test-Path $MsixPath) { Remove-Item -Force $MsixPath }

New-Item -ItemType Directory -Force -Path (Join-Path $StageDir "tests\audio") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $StageDir "Assets") | Out-Null

Copy-Item $ExePath (Join-Path $StageDir "egui-low-latency-mic-effects.exe")
Copy-Item (Join-Path $TestAudioDir "*.wav") (Join-Path $StageDir "tests\audio\")
Copy-Item (Join-Path $RepoRoot "msix\AppxManifest.xml") (Join-Path $StageDir "AppxManifest.xml")
Copy-Item (Join-Path $RepoRoot "msix\Assets\*.png") (Join-Path $StageDir "Assets\")
Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE")
Copy-Item (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") (Join-Path $StageDir "THIRD_PARTY_NOTICES.md")
Copy-Item (Join-Path $RepoRoot "PRIVACY.md") (Join-Path $StageDir "PRIVACY.md")
Copy-Item (Join-Path $RepoRoot "README.md") (Join-Path $StageDir "README.md")

Write-Host "Packing MSIX with $($MakeAppx.FullName)..."
& $MakeAppx.FullName pack /d $StageDir /p $MsixPath /o
if ($LASTEXITCODE -ne 0) {
    throw "makeappx.exe failed with exit code $LASTEXITCODE"
}

Write-Host "Packaged Microsoft Store MSIX: $MsixPath"
