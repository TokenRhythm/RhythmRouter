$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
Write-Host "==> [1/4] Building Web Console (web/dist)..." -ForegroundColor Cyan
Push-Location (Join-Path $Root "web")
try {
    pnpm run build
    if ($LASTEXITCODE -ne 0) { throw "Web build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

Write-Host "==> [2/4] Compiling standalone RhythmRouter.exe (release, embedded Web UI)..." -ForegroundColor Cyan
Push-Location $Root
try {
    cargo build --release --bin rhythm
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

Write-Host "==> [3/4] Packaging dist\RhythmRouter.exe..." -ForegroundColor Cyan
$DistDir = Join-Path $Root "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$OutExe = Join-Path $DistDir "RhythmRouter.exe"
Copy-Item -Force (Join-Path $Root "target\release\rhythm.exe") $OutExe

Write-Host "==> [4/4] Copying ONNX routing models (assets\models -> dist\models)..." -ForegroundColor Cyan
$ModelsSrc = Join-Path $Root "assets\models"
$ModelsDst = Join-Path $DistDir "models"
if (Test-Path $ModelsSrc) {
    # robocopy exit codes 0-7 are success; >= 8 is a real failure
    robocopy $ModelsSrc $ModelsDst /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "Failed to copy routing models (robocopy exit $LASTEXITCODE)" }
    $global:LASTEXITCODE = 0
} else {
    Write-Warning "assets\models not found; dist\models will be missing (semantic routing falls back to heuristics)."
}

$Info = Get-Item $OutExe
$SizeMb = [math]::Round($Info.Length / 1MB, 2)
Write-Host ""
Write-Host "Build succeeded: $OutExe ($SizeMb MB)" -ForegroundColor Green
Write-Host "Double-click RhythmRouter.exe to start the gateway and auto-open http://127.0.0.1:3425/" -ForegroundColor Green
