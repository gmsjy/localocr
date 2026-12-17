param(
    [string]$Version = "0.1.0",
    [ValidateSet("cpu", "directml")]
    [string]$Backend = "cpu"
)

$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$releaseDir = Join-Path $root "target\release"
$packageRoot = if ($Backend -eq "directml") { Join-Path $root "target\dml-target\release" } else { $releaseDir }
$distDir = Join-Path $root "dist"
$archive = Join-Path $distDir "localocr-$Version-win-x64-$Backend.zip"

$required = @("localocr.exe", "localocr-worker.exe", "localocr-cli.exe")
foreach ($name in $required) {
    $source = Join-Path $packageRoot $name
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Missing $source. Build with: cargo build --release --workspace"
    }
}

New-Item -ItemType Directory -Force -Path $distDir | Out-Null
if (Test-Path -LiteralPath $archive) {
    Remove-Item -LiteralPath $archive -Force
}

$staging = Join-Path $distDir ("staging-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $staging | Out-Null

try {
    foreach ($name in $required) {
        Copy-Item -LiteralPath (Join-Path $packageRoot $name) -Destination (Join-Path $staging $name) -Force
    }
    Copy-Item -LiteralPath (Join-Path $root "README.md") -Destination (Join-Path $staging "README.md") -Force
    Copy-Item -LiteralPath (Join-Path $root "LICENSE") -Destination (Join-Path $staging "LICENSE") -Force
    Copy-Item -LiteralPath (Join-Path $root "crates\rapidocr-core\LICENSE") -Destination (Join-Path $staging "LICENSE-rapidocr-core.txt") -Force

    $notice = @"
LocalOCR $Version ($Backend)

Offline OCR utilities. No telemetry. Recognition data stays local unless the
user explicitly configures a local OpenAI-compatible VLM endpoint.

First run installs the text model after confirmation. Model downloads use the
official model hosts and verify SHA-256 checksums.
"@
    Set-Content -LiteralPath (Join-Path $staging "THIRD-PARTY-NOTICES.txt") -Value $notice -Encoding UTF8

    if ($Backend -eq "directml") {
        $directml = Join-Path $packageRoot "DirectML.dll"
        if (Test-Path -LiteralPath $directml) {
            Copy-Item -LiteralPath $directml -Destination (Join-Path $staging "DirectML.dll") -Force
        }
    }

    Compress-Archive -Path (Join-Path $staging "*") -DestinationPath $archive -CompressionLevel Optimal
}
finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}

$hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$archive.sha256" -Value "$hash  $(Split-Path $archive -Leaf)" -Encoding ASCII

Write-Output $archive
Write-Output "$hash  $(Split-Path $archive -Leaf)"
