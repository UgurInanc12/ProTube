# ProTube

A Windows desktop prototype written in Rust. It analyzes YouTube links, organizes local media into sessions and runs conversions offline. The interface is in Turkish. No Python, yt-dlp, Node.js, browser cookies or remote conversion service is used.

**Download limitation** — This prototype can transfer directly supplied media URLs from a supported YouTube watch page. Many current pages provide only player-managed SABR streams. On those pages ProTube lists the reported formats, but cannot save the video or audio. Live metadata tests returned no direct streams. This is not a universal YouTube downloader. Streams requiring sign-in, DRM, signature processing or a live broadcast are unsupported. Use only material you are authorized to download.

## Run on Windows x64

Extract the complete portable folder and launch `ProTube.exe`. Leave `tools` next to it. The application does not install or download software on startup. A graphics driver supporting OpenGL is required.

- **Yeni indirme** accepts watch, short-link, Shorts, Music and embed URLs for a single video. Playlist parameters do not start a batch. With direct streams, choose a video, silent video, audio or available WebVTT track. The app can pair separate tracks. If only a combined stream exists it can extract MP3 locally. Signed URLs expire and may require analyzing again.
- **Dosya aç** copies media into a new session. Multiple files and drag-and-drop are supported. You can also import [your own exports from YouTube Studio](https://support.google.com/youtube/answer/56100).
- **Kütüphane** groups originals and outputs in a single directory per session. Choose any file in a session for the next operation. Open an existing library by selecting its parent folder in **Ayarlar**. Old `sessions.json` indexes are read without updating them. Local files must remain inside each session folder.
- **Kuyruk** runs one job at a time. Pause dispatch, remove pending jobs, cancel the current operation or retry a failed one. Active transfers are not resumable. A pending network read can delay cancellation. History lasts for the current process.
- **Ayarlar** stores the library root, automatic analysis preference and preferred encoder locally. Default library location is the user's Videos folder under `ProTube Sessions`.

## Media tools

Convert to MP4, MOV, MKV, AVI or WebM, strip sound, remux compatible streams, or export MP3, AAC, M4A, FLAC, WAV, OGG or Opus. CPU options include H.264, HEVC and AV1. NVENC, AMF and QSV depend on the driver, hardware and codec. Choose CPU if a hardware encoder fails. HDR re-encoding is disabled to avoid incorrect color conversion. Remuxing preserves the original streams where the destination allows them.

The Windows packaging script downloads the pinned [Gyan FFmpeg essentials build](https://www.gyan.dev/ffmpeg/builds/), checks its SHA-256 digest and places FFmpeg and FFprobe in the private tools directory. These separate executables are GPLv3-licensed. Their license, build configuration and corresponding source reference are in `tools/LICENSE` and `tools/README.txt`. [FFmpeg source](https://github.com/FFmpeg/FFmpeg/commit/946fcce07b) and [distribution guidance](https://ffmpeg.org/legal.html).

## Build and test

Use Windows x64, recent stable Rust with MSVC, Visual Studio C++ Build Tools, Windows SDK and PowerShell 7. The end user does not need these. Build and packaging require network access on the first run.

```powershell
cargo fmt --check
cargo clippy --release --locked --all-targets -- -D warnings
cargo test --release --locked
./package.ps1
```

The outputs are `portable/ProTube.exe` and `target/ProTube-Windows.zip`. A bare Cargo build does not populate the tools directory.

Optional integration tests after packaging

```powershell
New-Item -ItemType Directory -Force target/release/deps/tools | Out-Null
Copy-Item portable/tools/*.exe target/release/deps/tools
cargo test --release --locked packaged_media -- --ignored --nocapture
cargo test --release --locked live_metadata -- --ignored --nocapture
```

The offline integration test uses a one-second color frame with silent audio. It checks audio extraction, collision-safe repeated exports, conversion, stream copying, merging, session discovery and original-file preservation. The live test requests watch-page metadata only. It reports direct stream availability separately.

## Source layout

| Module | Responsibility |
| --- | --- |
| `main.rs`, `style.rs` | Native eframe/egui interface, background events and queue |
| `source.rs` | Link normalization, watch-page parsing and bounded streaming |
| `jobs.rs` | Import, transfer, pairing and file publication |
| `library.rs` | Session records, discovery and filename safety |
| `media.rs` | FFmpeg and FFprobe subprocesses, validation and cancellation |
