$ErrorActionPreference = "Stop"

$runtimeName = "vosk-win64-0.3.45"
$archiveName = "$runtimeName.zip"
$runtimeRoot = Join-Path $PSScriptRoot "..\models\vosk"
$libDir = Join-Path $runtimeRoot "lib"
$tempDir = Join-Path $runtimeRoot "_runtime_extract"
$archivePath = Join-Path $runtimeRoot $archiveName
$url = "https://github.com/alphacep/vosk-api/releases/download/v0.3.45/$archiveName"

New-Item -ItemType Directory -Force $libDir | Out-Null

if ((Test-Path (Join-Path $libDir "libvosk.dll")) -and (Test-Path (Join-Path $libDir "libvosk.lib"))) {
    Write-Host "Vosk runtime already exists: $libDir"
    exit 0
}

if (-not (Test-Path $archivePath)) {
    Write-Host "Downloading $archiveName ..."
    curl.exe -L $url -o $archivePath
    if ($LASTEXITCODE -ne 0) {
        if (Test-Path $archivePath) {
            Remove-Item -LiteralPath $archivePath -Force
        }
        throw "Failed to download Vosk runtime from $url"
    }
}

if (Test-Path $tempDir) {
    Remove-Item -LiteralPath $tempDir -Recurse -Force
}

New-Item -ItemType Directory -Force $tempDir | Out-Null

Write-Host "Extracting $archiveName ..."
tar -xf $archivePath -C $tempDir
if ($LASTEXITCODE -ne 0) {
    throw "Failed to extract Vosk runtime archive: $archivePath"
}

$dll = Get-ChildItem -Path $tempDir -Recurse -Filter "libvosk.dll" | Select-Object -First 1
$lib = Get-ChildItem -Path $tempDir -Recurse -Filter "libvosk.lib" | Select-Object -First 1

if ($null -eq $dll) {
    throw "libvosk.dll was not found in $archivePath"
}

Copy-Item -LiteralPath $dll.FullName -Destination $libDir -Force

if ($null -ne $lib) {
    Copy-Item -LiteralPath $lib.FullName -Destination $libDir -Force
} else {
    Write-Warning "libvosk.lib was not found. Rust linking may still need an import library."
}

Remove-Item -LiteralPath $tempDir -Recurse -Force
Write-Host "Vosk runtime ready: $libDir"
