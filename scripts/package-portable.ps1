param(
    [string]$Version = "0.1.0",
    [string]$PortableRoot = (Join-Path $PSScriptRoot "..\dist\LocalOCR-Portable")
)

$ErrorActionPreference = "Stop"

$scriptRoot = (Resolve-Path $PSScriptRoot).Path
$root = (Resolve-Path (Join-Path $scriptRoot "..")).Path
$releaseDir = Join-Path $root "target\release"
$sourceModels = if ($env:LOCALOCR_MODEL_DIR) { $env:LOCALOCR_MODEL_DIR } else { Join-Path $env:LOCALAPPDATA "LocalOCR\models" }
$sourceRuntimes = if ($env:LOCALOCR_RUNTIME_DIR) { $env:LOCALOCR_RUNTIME_DIR } else { Join-Path $env:LOCALAPPDATA "LocalOCR\runtimes" }

$portable = (Resolve-Path -Path (Split-Path -Parent $PortableRoot) -ErrorAction SilentlyContinue)
if (-not $portable) {
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $PortableRoot) | Out-Null
}
$portableRoot = [IO.Path]::GetFullPath($PortableRoot)
$portableRoot = $portableRoot.TrimEnd('\')
if ($portableRoot -eq $root -or $portableRoot.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)) {
    $insideWorkspace = $portableRoot.StartsWith((Join-Path $root 'dist') + '\', [StringComparison]::OrdinalIgnoreCase)
    if (-not $insideWorkspace) {
        throw "Refusing to use $portableRoot because it is inside the source tree outside dist."
    }
}

$exeFiles = @("localocr.exe", "localocr-worker.exe", "localocr-cli.exe")
foreach ($name in $exeFiles) {
    $source = Join-Path $releaseDir $name
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Missing $source. Build release first: cargo build --release --workspace -j 1"
    }
}

foreach ($source in @($sourceModels, $sourceRuntimes)) {
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Missing source directory: $source"
    }
}

New-Item -ItemType Directory -Force -Path $portableRoot | Out-Null
Copy-Item -LiteralPath (Join-Path $releaseDir "localocr.exe") -Destination (Join-Path $portableRoot "LocalOCR.exe") -Force
foreach ($name in @("localocr-worker.exe", "localocr-cli.exe")) {
    Copy-Item -LiteralPath (Join-Path $releaseDir $name) -Destination (Join-Path $portableRoot $name) -Force
}
Copy-Item -LiteralPath (Join-Path $root "README.md") -Destination (Join-Path $portableRoot "README.md") -Force
Copy-Item -LiteralPath (Join-Path $root "LICENSE") -Destination (Join-Path $portableRoot "LICENSE") -Force
Copy-Item -LiteralPath (Join-Path $root "crates\rapidocr-core\LICENSE") -Destination (Join-Path $portableRoot "LICENSE-rapidocr-core.txt") -Force

$directMl = Join-Path $releaseDir "DirectML.dll"
if (-not (Test-Path -LiteralPath $directMl)) {
    throw "Missing DirectML.dll in $releaseDir. Rebuild the release profile."
}
Copy-Item -LiteralPath $directMl -Destination (Join-Path $portableRoot "DirectML.dll") -Force

$modelsDir = Join-Path $portableRoot "models"
$runtimesDir = Join-Path $portableRoot "runtimes"
$configDir = Join-Path $portableRoot "config"
New-Item -ItemType Directory -Force -Path $configDir | Out-Null

Copy-Item -LiteralPath $sourceModels -Destination $modelsDir -Recurse -Force
Copy-Item -LiteralPath $sourceRuntimes -Destination $runtimesDir -Recurse -Force

$launcher = Join-Path $portableRoot "启动 LocalOCR.bat"
$launcherContent = @"
@echo off
setlocal
set "LOCALOCR_ROOT=%~dp0"
set "LOCALOCR_MODEL_DIR=%LOCALOCR_ROOT%models"
set "LOCALOCR_RUNTIME_DIR=%LOCALOCR_ROOT%runtimes"
set "APPDATA=%LOCALOCR_ROOT%config\AppData"
set "LOCALAPPDATA=%LOCALOCR_ROOT%config\LocalAppData"
if not exist "%APPDATA%" mkdir "%APPDATA%"
if not exist "%LOCALAPPDATA%" mkdir "%LOCALAPPDATA%"
start "" "%LOCALOCR_ROOT%LocalOCR.exe" %*
endlocal
"@
Set-Content -LiteralPath $launcher -Value $launcherContent -Encoding ASCII

$readme = Join-Path $portableRoot "PORTABLE.txt"
$readmeContent = @"
LocalOCR $Version portable Windows x64 bundle

Run: 启动 LocalOCR.bat

This bundle contains:
- LocalOCR UI, worker, and CLI
- PP-OCRv6 Small text model
- PP-DocLayoutV3 layout model
- PaddleOCR-VL 1.8 GGUF model and mmproj
- llama.cpp CPU runtime

Do not run LocalOCR.exe directly unless you set LOCALOCR_MODEL_DIR,
LOCALOCR_RUNTIME_DIR, LOCALAPPDATA, and APPDATA yourself.

All config, model, runtime, and temporary recognition data remain under this
portable directory or the Windows temp directory. No account, telemetry, or
cloud OCR service is used.
"@
Set-Content -LiteralPath $readme -Value $readmeContent -Encoding UTF8

$bytes = (Get-ChildItem -LiteralPath $portableRoot -Recurse -File -Force | Measure-Object Length -Sum).Sum
Write-Output $portableRoot
Write-Output ("Portable bundle size: {0:N2} GB" -f ($bytes / 1GB))
