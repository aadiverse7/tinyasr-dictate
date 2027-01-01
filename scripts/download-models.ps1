<#
.SYNOPSIS
    Downloads and decompresses the required TinyASR model files into a models\ directory.
.PARAMETER OutDir
    Destination directory (defaults to .\models relative to the repository root).
#>
param(
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $OutDir = Join-Path $repoRoot "models"
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$baseUrl = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models"
$files = @(
    @{ Gz = "en-ru-uk.tzf.gz";    Out = "en-ru-uk.tzf" },
    @{ Gz = "silero_vad.onnx.gz"; Out = "silero_vad.onnx" }
)

foreach ($f in $files) {
    $target = Join-Path $OutDir $f.Out
    if (Test-Path $target) {
        Write-Host "Already exists: $target"
        continue
    }

    $tmpGz = Join-Path $env:TEMP "$($f.Gz).$PID.tmp"
    $tmpOut = "$target.$PID.tmp"
    $url = "$baseUrl/$($f.Gz)"

    try {
        Write-Host "Downloading $url ..."
        Invoke-WebRequest -Uri $url -OutFile $tmpGz -UseBasicParsing

        Write-Host "Decompressing -> $target ..."
        $inStream = [System.IO.File]::OpenRead($tmpGz)
        try {
            $gzStream = New-Object System.IO.Compression.GZipStream($inStream, [System.IO.Compression.CompressionMode]::Decompress)
            try {
                $outStream = [System.IO.File]::Create($tmpOut)
                try {
                    $gzStream.CopyTo($outStream)
                } finally {
                    $outStream.Dispose()
                }
            } finally {
                $gzStream.Dispose()
            }
        } finally {
            $inStream.Dispose()
        }

        Move-Item -Path $tmpOut -Destination $target -Force
        $mb = [math]::Round((Get-Item $target).Length / 1MB, 2)
        Write-Host "Ready: $target ($mb MB)"
    } finally {
        Remove-Item -Path $tmpGz -Force -ErrorAction SilentlyContinue
        if (Test-Path $tmpOut) {
            Remove-Item -Path $tmpOut -Force -ErrorAction SilentlyContinue
        }
    }
}
