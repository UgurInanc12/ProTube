# Run in PowerShell 7 from a Windows checkout. No installed media tools are used.
param([switch]$SkipZip, [switch]$StageOnly)
$ErrorActionPreference = 'Stop'

function Get-PinnedAsset($FileName, $Url, $Sha256) {
    $path = Join-Path $PWD "target/$FileName"
    if ((Test-Path -LiteralPath $path) -and (Get-FileHash -LiteralPath $path).Hash -eq $Sha256) {
        return $path
    }
    Invoke-WebRequest $Url -OutFile $path
    if ((Get-FileHash -LiteralPath $path).Hash -ne $Sha256) { throw "$FileName checksum mismatch" }
    return $path
}

function Expand-ToolFiles($Archive, $Root, $Mapping, $Destination) {
    $zip = [IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($item in $Mapping.Keys) {
            $entry = $zip.GetEntry("$Root/$item")
            if (!$entry) { throw "Missing $Root/$item" }
            $name = $Mapping[$item]
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $Destination $name),$true)
            "tools/$name"
        }
    } finally { $zip.Dispose() }
}

Push-Location $PSScriptRoot
try {
    cargo build --locked --release
    if ($LASTEXITCODE) { throw 'Rust build failed' }
    $ff = 'ffmpeg-9.0.2-essentials_build'
    $node = 'node-v24.24.0-win-x64'
    $yt = '2026.12.12'
    $ffUrl = "https://www.gyan.dev/ffmpeg/builds/packages/$ff.zip"
    $nodeUrl = "https://nodejs.org/dist/v24.24.0/$node.zip"
    $ytUrl = "https://github.com/yt-dlp/yt-dlp/releases/download/$yt/yt-dlp_win.zip"
    $ffArchive = Get-PinnedAsset "$ff.zip" $ffUrl '60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba'
    $nodeArchive = Get-PinnedAsset "$node.zip" $nodeUrl '97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc'
    $ytArchive = Get-PinnedAsset "yt-dlp-${yt}_win.zip" $ytUrl '838224680e56894d2873fad6441c29a6f52641d96f7ecfd03dd3c799be53a9d7'
    $ytLicense = Get-PinnedAsset "yt-dlp-$yt-LICENSE.txt" "https://raw.githubusercontent.com/yt-dlp/yt-dlp/$yt/LICENSE" '7e12e5df4bae12cb21581ba157ced20e1986a0508dd10d0e8a4ab9a4cf94e85c'

    $out = if ($StageOnly) { Join-Path $PWD 'target/staging' } else { Join-Path $PWD 'portable' }
    $tools = Join-Path $out 'tools'
    New-Item -ItemType Directory -Force $tools | Out-Null
    $files = @('ProTube.exe','README.md','tools/SOURCES.txt','tools/yt-dlp/LICENSE.txt')
    $files += Expand-ToolFiles $ffArchive $ff @{
        'bin/ffmpeg.exe'='ffmpeg.exe'; 'bin/ffprobe.exe'='ffprobe.exe'
        'LICENSE'='LICENSE'; 'README.txt'='README.txt'
    } $tools
    $files += Expand-ToolFiles $nodeArchive $node @{
        'node.exe'='node.exe'; 'LICENSE'='node-LICENSE.txt'
    } $tools

    # Only use entries in the verified upstream archive, never enumerate local tool folders.
    $ytDir = Join-Path $tools 'yt-dlp'
    $zip = [IO.Compression.ZipFile]::OpenRead($ytArchive)
    try {
        [IO.Compression.ZipFileExtensions]::ExtractToDirectory($zip,$ytDir,$true)
        foreach ($entry in $zip.Entries) {
            if ($entry.Name) { $files += "tools/yt-dlp/$($entry.FullName)" }
        }
    } finally { $zip.Dispose() }
    Copy-Item -LiteralPath $ytLicense -Destination (Join-Path $ytDir 'LICENSE.txt')
    @"
FFmpeg and FFprobe 9.0.2 essentials x64
$ffUrl
Source https://github.com/FFmpeg/FFmpeg/commit/946fcce07b
See LICENSE and README.txt for the license and build configuration.

yt-dlp $yt for Windows x64, including its Python runtime and dependencies
$ytUrl
Source https://github.com/yt-dlp/yt-dlp/tree/$yt
See yt-dlp/LICENSE.txt and yt-dlp/_internal/THIRD_PARTY_LICENSES.txt for licenses and component sources.

Node.js 24.24.0 Windows x64 runtime
$nodeUrl
Source https://github.com/nodejs/node/tree/v24.24.0
See node-LICENSE.txt.
"@ | Set-Content -LiteralPath (Join-Path $tools 'SOURCES.txt') -Encoding utf8
    Copy-Item -LiteralPath target/release/ProTube.exe -Destination $out
    Copy-Item -LiteralPath README.md -Destination $out
    if (!$SkipZip) {
        # Only package allowlisted files, never any local sessions or preferences.
        $package = Join-Path $PWD 'target/ProTube-Windows.zip'
        $stream = [IO.File]::Create($package)
        try {
            $bundle = [IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create)
            try {
                foreach ($file in $files) {
                    [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($bundle,(Join-Path $out $file),"ProTube/$file",[IO.Compression.CompressionLevel]::Fastest) | Out-Null
                }
            } finally { $bundle.Dispose() }
        } finally { $stream.Dispose() }
        Get-FileHash $package
    }
} finally { Pop-Location }
