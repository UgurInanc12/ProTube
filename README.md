# ProTube

A Windows desktop app with a Turkish interface built in Rust. It uses [yt-dlp](https://github.com/yt-dlp/yt-dlp) for YouTube format discovery and downloads, [Node.js](https://nodejs.org/) for JavaScript support and [FFmpeg](https://ffmpeg.org/) for local media processing. All tools are bundled in the portable package. No separate Python or Node.js installation is needed.

**Supported sources** — Use only content you are authorized to download. ProTube accepts public videos, Shorts and individual YouTube Music links. It does not import cookies or sign in. Age verification, private videos, DRM, live broadcasts, regional restrictions and service changes can prevent downloads. A listed format is not a guarantee of availability.

## Run on Windows x64

Extract the complete portable ZIP and launch `ProTube.exe`. Leave `tools` next to it. The application does not install or download software on startup. A graphics driver supporting OpenGL is required. Older single-EXE releases use a different architecture.

- **Yeni indirme** analyzes one video at a time. Playlist parameters do not start a batch. Choose video with sound, silent video, audio or a WebVTT track where available. Choose any available resolution in the dropdown. **Video + ses** and **Yalnız ses** share the same audio language and quality controls. The original or default language is preferred when identified. **Otomatik** and manual bitrate/format choices use only the selected language. If only combined streams exist the app can extract MP3 locally.
- **Dosya aç** copies media into a new session. Multiple files and drag-and-drop are supported. You can also import [your own exports from YouTube Studio](https://support.google.com/youtube/answer/56100).
- **Kütüphane** groups originals and outputs in a single directory per session. Choose any file in a session for the next operation. Open an existing library by selecting its parent folder in **Ayarlar**. Old `sessions.json` indexes are read without updating them. Local files must remain inside each session folder.
- **Kuyruk** runs one job at a time. Pause dispatch, remove pending jobs, cancel the current operation or retry a failed one. Active transfers are not resumable. A pending network read can delay cancellation. History lasts for the current process.
- **Ayarlar** stores the library root, automatic analysis preference and preferred encoder locally. Default library location is the user's Videos folder under `ProTube Sessions`.

## Media tools

The Rust app reads public watch-page metadata and uses its direct transfer path when direct URLs are available. For player-managed streams it calls a bundled yt-dlp process, parses the format list and passes the selected format ID to yt-dlp at download time. Downloads are saved in a private working folder, validated with FFprobe and published without replacing existing files. ProTube is independent of the upstream projects.

The package pins [yt-dlp 2026.12.12](https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.12) for Windows x64, which includes a Python runtime, and [Node.js 24.24.0](https://nodejs.org/dist/v24.24.0/). The yt-dlp source uses the Unlicense. The [bundled executable includes GPLv3+ components](https://github.com/yt-dlp/yt-dlp#license). See `tools/SOURCES.txt`, `tools/yt-dlp/LICENSE.txt`, `tools/yt-dlp/_internal/THIRD_PARTY_LICENSES.txt` and `tools/node-LICENSE.txt` for component sources and notices.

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
Get-ChildItem portable/tools | Copy-Item -Destination target/release/deps/tools -Recurse -Force
cargo test --release --locked packaged_media -- --ignored --nocapture
cargo test --release --locked live_metadata -- --ignored --nocapture
```

The offline integration test uses a one-second color frame with silent audio. It checks audio extraction, collision-safe repeated exports, conversion, stream copying, merging, session discovery and original-file preservation. The live metadata test lists formats without downloading the video.

For an authorized clip with separate MP4 and M4A tracks, set `PROTUBE_AV_TEST_URL` and run `cargo test --release --locked live_pair_and_extract -- --ignored --nocapture`. This checks video and audio downloads, merging, duration and MP3 extraction. The optional `live_watch_checks` diagnostic expects `PROTUBE_WATCH_TESTS` to contain two public IDs and one age-restricted ID, separated by commas.

To check a video you are authorized to save, set the environment variable `PROTUBE_VIDEO_TEST_URL` to its watch URL. Run `cargo test --release --locked live_lowest_video -- --ignored --nocapture` with the packaged tools installed as above. The test saves the lowest available video-only track under `target/live-media`, checks height, tracks and duration, and decodes the whole file. The loopback transfer in `packaged_media` cannot establish YouTube availability.

## Source layout

| Module | Responsibility |
| --- | --- |
| `main.rs`, `style.rs` | Native eframe/egui interface, background events and queue |
| `source.rs` | Link normalization, watch-page parsing and bounded streaming |
| `downloader.rs` | Packaged yt-dlp, Node.js, format selection, progress and cancellation |
| `jobs.rs` | Import, transfer, pairing and file publication |
| `library.rs` | Session records, discovery and filename safety |
| `media.rs` | FFmpeg and FFprobe subprocesses, validation and cancellation |
