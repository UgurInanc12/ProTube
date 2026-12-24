use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct Info {
    pub video: bool,
    pub audio: bool,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub description: String,
}

#[derive(Clone, Debug)]
pub enum Action {
    Merge,
    Silent,
    Convert {
        codec: String,
        device: String,
        bitrate_kbps: u32,
    },
    Extract {
        bitrate_kbps: u32,
    },
    Remux,
}

fn tool(name: &str) -> Result<Command> {
    let path = std::env::current_exe()?.with_file_name("tools").join(name);
    ensure!(
        path.is_file(),
        "Paket eksik. {} bulunamadı.",
        path.display()
    );
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd.args(["-v", "error"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

fn input_file(cmd: &mut Command, path: &Path) -> Result<()> {
    ensure!(path.is_file(), "Dosya bulunamadı. {}", path.display());
    // Local processing must not follow playlists or open network protocols.
    cmd.args([
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpegts,mpeg,asf,mp3,aac,wav,flac,ogg",
        "-i",
    ])
    .arg(std::path::absolute(path)?);
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    Ok(())
}

fn capture(mut pipe: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    pipe.by_ref().take(limit).read_to_end(&mut data)?;
    io::copy(&mut pipe, &mut io::sink())?;
    Ok(data)
}

// Drain both pipes independently so cancellation also works while a tool is silent.
fn run(
    mut cmd: Command,
    cancel: &AtomicBool,
    track: Option<(f64, &dyn Fn(f32))>,
) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    let mut child = cmd.spawn().context("Medya aracı başlatılamadı.")?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let micros = AtomicU64::new(0);
    let encoding = track.is_some();
    let started = Instant::now();
    thread::scope(|scope| {
        let errors = scope.spawn(|| capture(stderr, 8192));

        let data = scope.spawn(|| {
            if !encoding {
                return capture(stdout, 1024 * 1024);
            }
            for line in BufReader::new(stdout).lines() {
                if let Some(t) = line?
                    .strip_prefix("out_time_us=")
                    .and_then(|v| v.parse().ok())
                {
                    micros.fetch_max(t, Ordering::Relaxed);
                }
            }
            Ok(Vec::new())
        });
        let status = loop {
            let timed_out = !encoding && started.elapsed() > Duration::from_secs(30);
            if cancel.load(Ordering::Relaxed) || timed_out {
                let _ = child.kill();
                let _ = child.wait();
                check_cancel(cancel)?;
                bail!("Medya incelemesi zaman aşımına uğradı.");
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => (),
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(err).context("Medya işlemi izlenemedi.");
                }
            }
            if let Some((duration, progress)) = track
                && duration > 0.0
            {
                progress((micros.load(Ordering::Relaxed) as f64 / 1e6 / duration).min(0.99) as f32);
            }
            thread::sleep(Duration::from_millis(60));
        };
        let errors = errors.join().unwrap()?;
        ensure!(
            status.success(),
            "Medya işlemi başarısız ({status}). {}",
            String::from_utf8_lossy(&errors).trim()
        );
        check_cancel(cancel)?;
        Ok(data.join().unwrap()?)
    })
}

pub fn probe(path: &Path) -> Result<Info> {
    probe_cancellable(path, &AtomicBool::new(false))
}

pub fn probe_cancellable(path: &Path, cancel: &AtomicBool) -> Result<Info> {
    inspect(path, cancel).map(|(info, _)| info)
}

fn inspect(path: &Path, cancel: &AtomicBool) -> Result<(Info, bool)> {
    let mut cmd = tool("ffprobe.exe")?;
    cmd.args(["-of", "json", "-show_entries",
        "stream=codec_type,codec_name,width,height,color_transfer:stream_disposition=attached_pic:format=duration"]);
    input_file(&mut cmd, path)?;
    let bytes = run(cmd, cancel, None)?;
    parse_info(&serde_json::from_slice(&bytes).context("Medya bilgileri okunamadı.")?)
}

fn parse_info(data: &Value) -> Result<(Info, bool)> {
    let streams = data["streams"].as_array().context("Medya akışı yok.")?;
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1);
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    ensure!(
        video.is_some() || audio.is_some(),
        "Görüntü veya ses akışı bulunamadı."
    );
    let duration = data["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or_default();
    let mut parts = Vec::new();
    let mut width = 0;
    let mut height = 0;
    let mut hdr = false;
    if let Some(v) = video {
        width = v["width"].as_u64().unwrap_or_default() as u32;
        height = v["height"].as_u64().unwrap_or_default() as u32;
        ensure!(width > 0 && height > 0, "Video çözünürlüğü okunamadı.");
        hdr = matches!(
            v["color_transfer"].as_str(),
            Some("smpte2084" | "arib-std-b67")
        );
        parts.push(format!(
            "{width}×{height} {}",
            v["codec_name"].as_str().unwrap_or("video")
        ));
        if hdr {
            parts.push("HDR".into());
        }
    }
    if let Some(a) = audio {
        parts.push(a["codec_name"].as_str().unwrap_or("ses").into());
    }
    if duration > 0.0 {
        let s = duration.round() as u64;
        parts.push(format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60));
    }
    Ok((
        Info {
            video: video.is_some(),
            audio: audio.is_some(),
            width,
            height,
            duration,
            description: parts.join(" · "),
        },
        hdr,
    ))
}

pub fn compatible(ext: &str, codec: &str) -> bool {
    match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "mp4" | "mkv" => matches!(codec, "H.264" | "HEVC" | "AV1"),
        "mov" => matches!(codec, "H.264" | "HEVC"),
        "avi" => codec == "H.264",
        "webm" => codec == "AV1",
        _ => false,
    }
}

fn encoder(codec: &str, device: &str) -> Result<String> {
    let (base, cpu) = match codec {
        "H.264" => ("h264", "libx264"),
        "HEVC" => ("hevc", "libx265"),
        "AV1" => ("av1", "libaom-av1"),
        _ => bail!("Bilinmeyen video kodeki."),
    };
    match device {
        "CPU" => Ok(cpu.into()),
        "NVENC" | "AMF" | "QSV" => Ok(format!("{base}_{}", device.to_ascii_lowercase())),
        _ => bail!("Bilinmeyen kodlama cihazı."),
    }
}

fn options(cmd: &mut Command, action: &Action, ext: &str) -> Result<()> {
    if !matches!(action, Action::Extract { .. }) {
        ensure!(
            matches!(ext, "mp4" | "mkv" | "mov" | "avi" | "webm"),
            "Desteklenmeyen video biçimi."
        );
    }
    match action {
        Action::Merge => {
            cmd.args(["-map", "0:V:0", "-map", "1:a:0", "-c", "copy"]);
        }
        Action::Silent => {
            cmd.args(["-map", "0:V:0", "-an", "-c", "copy"]);
        }
        Action::Remux => {
            cmd.args(["-map", "0:V?", "-map", "0:a?", "-map", "0:s?", "-c", "copy"]);
        }
        Action::Convert {
            codec,
            device,
            bitrate_kbps,
        } => {
            ensure!(compatible(ext, codec), "{codec} ile {ext} uyumsuz.");
            ensure!(*bitrate_kbps > 0, "Video bit hızı sıfır olamaz.");
            let audio = match ext {
                "webm" => "libopus",
                "avi" => "libmp3lame",
                _ => "aac",
            };
            cmd.args(["-map", "0:V:0", "-map", "0:a:0?", "-c:v"])
                .arg(encoder(codec, device)?)
                .args([
                    "-b:v",
                    &format!("{bitrate_kbps}k"),
                    "-vf",
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    audio,
                    "-b:a",
                    "192k",
                ]);
            if codec == "AV1" && device == "CPU" {
                cmd.args(["-cpu-used", "6", "-row-mt", "1"]);
            }
            if matches!(ext, "mp4" | "mov") {
                cmd.args(["-movflags", "+faststart"]);
                if codec == "HEVC" {
                    cmd.args(["-tag:v", "hvc1"]);
                }
            }
        }
        Action::Extract { bitrate_kbps } => {
            let codec = match ext {
                "mp3" => "libmp3lame",
                "aac" | "m4a" => "aac",
                "wav" => "pcm_s16le",
                "ogg" => "libvorbis",
                "flac" => "flac",
                "opus" => "libopus",
                _ => bail!("Desteklenmeyen ses biçimi."),
            };
            cmd.args(["-map", "0:a:0", "-vn", "-c:a", codec]);
            if !matches!(ext, "wav" | "flac") {
                ensure!(
                    (32..=320).contains(bitrate_kbps),
                    "Ses bit hızı 32–320 kbps olmalı."
                );
                cmd.args(["-b:a", &format!("{bitrate_kbps}k")]);
            }
        }
    }
    Ok(())
}

// MoveFileW fails if the destination appeared while encoding, including on FAT volumes.
#[cfg(windows)]
pub(crate) fn publish(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: Both NUL-terminated buffers live until the synchronous call returns.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn publish(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

pub fn process(
    input: &Path,
    second: Option<&Path>,
    output: &Path,
    action: &Action,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<()> {
    static JOB: AtomicU64 = AtomicU64::new(0);
    check_cancel(cancel)?;
    let output = std::path::absolute(output)?;
    ensure!(
        !output.try_exists()?,
        "Hedef dosya zaten var. {}",
        output.display()
    );
    let ext = output
        .extension()
        .and_then(|s| s.to_str())
        .context("Hedef uzantısı eksik.")?
        .to_ascii_lowercase();
    let mut cmd = tool("ffmpeg.exe")?;
    cmd.args([
        "-nostdin",
        "-n",
        "-nostats",
        "-xerror",
        "-abort_on",
        "empty_output_stream",
        "-progress",
        "pipe:1",
    ]);
    input_file(&mut cmd, input)?;
    if matches!(action, Action::Merge) {
        let audio = second.context("Birleştirme için ses dosyası gerekli.")?;
        input_file(&mut cmd, audio)?;
    }
    options(&mut cmd, action, &ext)?;
    let (source, hdr) = inspect(input, cancel)?;
    let expected = match action {
        Action::Merge => (true, true),
        Action::Silent => (true, false),
        Action::Convert { .. } => {
            ensure!(
                !hdr,
                "HDR video dönüştürme desteklenmiyor. Kapsayıcı değiştirerek HDR’yi koruyabilirsiniz."
            );
            (true, source.audio)
        }
        Action::Extract { .. } => (false, true),
        Action::Remux => (source.video, source.audio),
    };
    ensure!(!expected.0 || source.video, "Kaynakta video yok.");
    ensure!(
        !matches!(action, Action::Extract { .. }) || source.audio,
        "Kaynakta ses yok."
    );
    let dir = output.with_file_name(format!(
        ".protube-{}-{}",
        std::process::id(),
        JOB.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).context("Geçici çıktı klasörü oluşturulamadı.")?;
    let temp = dir.join(format!("media.{ext}"));
    let result = (|| -> Result<()> {
        cmd.arg(&temp);
        run(cmd, cancel, Some((source.duration, progress)))?;
        let (info, _) = inspect(&temp, cancel)?;
        ensure!(
            (info.video, info.audio) == expected,
            "Çıktıda beklenen akışlar bulunamadı."
        );
        check_cancel(cancel)?;
        publish(&temp, &output)
            .context("Çıktı kaydedilemedi. Hedef adını ve klasör izinlerini kontrol edin.")?;
        progress(1.0);
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    let _ = fs::remove_dir(dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cover_art_is_not_video() {
        let (info, _) = parse_info(&json!({"streams": [
            {"codec_type":"video","disposition":{"attached_pic":1}},
            {"codec_type":"audio","codec_name":"opus"}
        ],"format":{"duration":"NaN"}}))
        .unwrap();
        assert!(!info.video && info.audio);
        assert_eq!(info.duration, 0.0);
        assert!(parse_info(&json!({"streams":[]})).is_err());
    }

    #[test]
    fn check_profiles() {
        assert!(!compatible("webm", "H.264"));
        assert!(!compatible("avi", "HEVC"));
        assert!(compatible("WEBM", "AV1"));
        assert_eq!(encoder("HEVC", "QSV").unwrap(), "hevc_qsv");
        assert!(encoder("H.264", "auto").is_err());
        let mut cmd = Command::new("ffmpeg");
        assert!(options(&mut cmd, &Action::Extract { bitrate_kbps: 321 }, "mp3").is_err());
        assert!(options(&mut cmd, &Action::Extract { bitrate_kbps: 0 }, "flac").is_ok());
    }

    #[test]
    fn publication_never_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("protube-publish-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (source, target) = (dir.join("new"), dir.join("old"));
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        assert!(publish(&source, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        fs::remove_file(&target).unwrap();
        publish(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let _ = fs::remove_file(source);
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
