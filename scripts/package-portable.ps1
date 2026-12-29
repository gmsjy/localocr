param(
    [string]$Version = "0.1.0",
    [string]$PortableRoot = (Join-Path $PSScriptRoot "..\dist\LocalOCR-Portable"),
    [string]$ReleaseDir = ""
)

$ErrorActionPreference = "Stop"

$scriptRoot = (Resolve-Path $PSScriptRoot).Path
$root = (Resolve-Path (Join-Path $scriptRoot "..")).Path
$releaseDir = if ($ReleaseDir) { $ReleaseDir } else { Join-Path $root "target\release" }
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
    throw "Missing DirectML.dll in $releaseDir. ONNX Runtime on Windows requires DirectML.dll beside the executables."
}
Copy-Item -LiteralPath $directMl -Destination (Join-Path $portableRoot "DirectML.dll") -Force

$modelsDir = Join-Path $portableRoot "models"
$runtimesDir = Join-Path $portableRoot "runtimes"
$configDir = Join-Path $portableRoot "config"
New-Item -ItemType Directory -Force -Path $modelsDir, $runtimesDir, $configDir | Out-Null

$portablePrefix = $portableRoot + '\'
foreach ($pair in @(@{ Source = $sourceModels; Target = $modelsDir; Name = 'models' }, @{ Source = $sourceRuntimes; Target = $runtimesDir; Name = 'runtimes' })) {
    $nested = Join-Path $pair.Target $pair.Name
    $fullNested = [IO.Path]::GetFullPath($nested)
    if ((Test-Path -LiteralPath $nested) -and $fullNested.StartsWith($portablePrefix, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $nested -Recurse -Force
    }
    $resolvedSource = [IO.Path]::GetFullPath($pair.Source).TrimEnd('\')
    $resolvedTarget = [IO.Path]::GetFullPath($pair.Target).TrimEnd('\')
    if (-not ($resolvedSource.StartsWith($resolvedTarget + '\', [StringComparison]::OrdinalIgnoreCase))) {
        Copy-Item -Path (Join-Path $pair.Source '*') -Destination $pair.Target -Recurse -Force
    }
}

$launcher = Join-Path $portableRoot "启动 LocalOCR.bat"
$launcherFull = [IO.Path]::GetFullPath($launcher)
foreach ($existingBat in Get-ChildItem -LiteralPath $portableRoot -Filter "*.bat" -File -Force) {
    $existingFull = [IO.Path]::GetFullPath($existingBat.FullName)
    if ($existingFull.StartsWith($portablePrefix, [StringComparison]::OrdinalIgnoreCase) -and $existingFull -ne $launcherFull) {
        Remove-Item -LiteralPath $existingFull -Force
    }
}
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

Run options:
- Double-click LocalOCR.exe directly, or run 启动 LocalOCR.bat.
  Both automatically use this folder's config\, models\, and runtimes\.
- Windows startup is off by default. If you enable "开机自启" in Settings,
  startup entries also read config and models from this folder automatically.

This bundle contains:
- LocalOCR UI, worker, and CLI
- PP-OCRv6 Small text model
- PP-DocLayoutV3 layout model
- PaddleOCR-VL 1.8 GGUF model and mmproj
- llama.cpp CPU runtime (and Vulkan runtime when present in the source runtimes folder)

Keep PORTABLE.txt together with LocalOCR.exe so portable mode stays enabled.
Do not copy LocalOCR.exe out of this folder by itself.

All config and model/runtime files stay under this portable directory (job
temporary images are written to the Windows temp directory and cleaned up).
No account, telemetry, or cloud OCR service is used.
"@
Set-Content -LiteralPath $readme -Value $readmeContent -Encoding UTF8

$bytes = (Get-ChildItem -LiteralPath $portableRoot -Recurse -File -Force | Measure-Object Length -Sum).Sum
Write-Output $portableRoot
Write-Output ("Portable bundle size: {0:N2} GB" -f ($bytes / 1GB))
