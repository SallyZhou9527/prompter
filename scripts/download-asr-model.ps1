$ErrorActionPreference = "Stop"

$modelName = "sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20"
$archiveName = "$modelName.tar.bz2"
$modelRoot = Join-Path $PSScriptRoot "..\models\asr"
$archivePath = Join-Path $modelRoot $archiveName
$modelPath = Join-Path $modelRoot $modelName
$url = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$archiveName"

New-Item -ItemType Directory -Force $modelRoot | Out-Null

if (Test-Path $modelPath) {
    Write-Host "ASR model already exists: $modelPath"
    exit 0
}

if (-not (Test-Path $archivePath)) {
    Write-Host "Downloading $modelName ..."
    curl.exe -L $url -o $archivePath
    if ($LASTEXITCODE -ne 0) {
        if (Test-Path $archivePath) {
            Remove-Item -LiteralPath $archivePath -Force
        }
        throw "Failed to download ASR model from $url"
    }
}

Write-Host "Extracting $archiveName ..."
tar -xjf $archivePath -C $modelRoot
if ($LASTEXITCODE -ne 0) {
    throw "Failed to extract ASR model archive: $archivePath"
}

Write-Host "ASR model ready: $modelPath"
