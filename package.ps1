# Run in PowerShell 7 from a Windows checkout. No installed media tools are used.
param([switch]$SkipZip)
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    cargo build --locked --release
    if ($LASTEXITCODE) { throw 'Rust build failed' }
    $name = 'ffmpeg-9.0.2-essentials_build'
    $expected = '60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba'
    $archive = Join-Path $PWD "target/$name.zip"
    if (!(Test-Path -LiteralPath $archive) -or (Get-FileHash $archive).Hash -ne $expected) {
        Invoke-WebRequest "https://www.gyan.dev/ffmpeg/builds/packages/$name.zip" -OutFile $archive
    }
    if ((Get-FileHash $archive).Hash -ne $expected) { throw 'FFmpeg checksum mismatch' }
    $out = Join-Path $PWD 'portable'
    $tools = Join-Path $out 'tools'
    New-Item -ItemType Directory -Force $tools | Out-Null
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        foreach ($item in 'bin/ffmpeg.exe','bin/ffprobe.exe','LICENSE','README.txt') {
            $entry = $zip.GetEntry("$name/$item")
            if (!$entry) { throw "Missing $item" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $tools $entry.Name),$true)
        }
    } finally { $zip.Dispose() }
    Copy-Item -LiteralPath target/release/ProTube.exe -Destination $out
    Copy-Item -LiteralPath README.md -Destination $out
    if (!$SkipZip) {
        # Only package allowlisted files, never any local sessions or preferences.
        $package = Join-Path $PWD 'target/ProTube-Windows.zip'
        $stream = [IO.File]::Create($package)
        try {
            $bundle = [IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create)
            try {
                foreach ($file in 'ProTube.exe','README.md','tools/ffmpeg.exe','tools/ffprobe.exe','tools/LICENSE','tools/README.txt') {
                    [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($bundle,(Join-Path $out $file),"ProTube/$file",[IO.Compression.CompressionLevel]::Fastest) | Out-Null
                }
            } finally { $bundle.Dispose() }
        } finally { $stream.Dispose() }
        Get-FileHash $package
    }
} finally { Pop-Location }
