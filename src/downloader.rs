//! Packaged yt-dlp. Pass only canonical public watch URLs, never a shell command.
use crate::source::Stream;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

fn command() -> Result<Command> {
    let tools = std::env::current_exe()?.with_file_name("tools");
    let exe = tools.join("yt-dlp/yt-dlp.exe");
    let node = tools.join("node.exe");
    ensure!(
        exe.is_file() && node.is_file(),
        "İndirme araçları eksik. ZIP dosyasını tools klasörüyle birlikte çıkar."
    );
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-playlist",
            "--no-cache-dir",
            "--no-warnings",
            "--no-colors",
            "--encoding",
            "utf-8",
            "--socket-timeout",
            "15",
            "--retries",
            "2",
            "--fragment-retries",
            "2",
            "--abort-on-unavailable-fragments",
            "-4",
            "--no-js-runtimes",
            "--js-runtimes",
        ])
        .arg(format!("node:{}", node.display()))
        .arg("--ffmpeg-location")
        .arg(tools);
    Ok(cmd)
}

#[cfg(windows)]
fn attach_job(child: &std::process::Child) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: the new handle is owned here, the child handle is borrowed, and
    // the kernel copies the correctly sized limits structure synchronously.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

fn read_limit(mut pipe: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(limit).read_to_end(&mut bytes)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}
fn failure(stderr: &[u8]) -> anyhow::Error {
    let msg = String::from_utf8_lossy(stderr).to_lowercase();
    let reason = if msg.contains("age") && (msg.contains("confirm") || msg.contains("restricted")) {
        "YouTube yaş doğrulaması istiyor."
    } else if msg.contains("sign in") || msg.contains("login required") {
        "YouTube oturum doğrulaması istiyor."
    } else if msg.contains("403") {
        "YouTube akışa erişimi reddetti (403). Bağlantıyı yeniden analiz et."
    } else if msg.contains("429") {
        "YouTube istek sınırına ulaşıldı. Daha sonra tekrar dene."
    } else if msg.contains("requested format") {
        "Seçilen biçim artık sunulmuyor. Videoyu yeniden analiz et."
    } else if msg.contains("no space") {
        "Hedef diskte yeterli boş alan yok."
    } else if msg.contains("timed out") {
        "Bağlantı zaman aşımına uğradı."
    } else {
        "yt-dlp işlemi tamamlayamadı. Bağlantıyı ve araçların güncelliğini kontrol et."
    };
    anyhow::anyhow!(reason)
}
fn run(
    mut cmd: Command,
    id: &str,
    cancel: &AtomicBool,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<Vec<u8>> {
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    let mut child = cmd
        .arg("--")
        .arg(format!("https://www.youtube.com/watch?v={id}"))
        .spawn()
        .context("yt-dlp başlatılamadı.")?;
    #[cfg(windows)]
    let job = match attach_job(&child) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.into());
        }
    };
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let done = AtomicU64::new(0);
    let total = AtomicU64::new(0);
    let started = Instant::now();
    let downloading = progress.is_some();
    thread::scope(|scope| {
        let errors = scope.spawn(|| read_limit(stderr, 65536));
        let data = scope.spawn(|| {
            if !downloading {
                return read_limit(stdout, 32 * 1024 * 1024);
            }
            for line in BufReader::new(stdout).lines() {
                let line = line?;
                if let Some(fields) = line.strip_prefix("PT:") {
                    let mut parts = fields.split(':');
                    if let Some(bytes) = parts.next().and_then(|v| v.parse().ok()) {
                        done.store(bytes, Ordering::Relaxed);
                        total.store(
                            parts.find_map(|v| v.parse().ok()).unwrap_or_default(),
                            Ordering::Relaxed,
                        );
                    }
                }
            }
            Ok(Vec::new())
        });
        let result = loop {
            let cancelled = cancel.load(Ordering::Relaxed);
            if cancelled || (!downloading && started.elapsed() > Duration::from_secs(90)) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(anyhow::anyhow!(if cancelled {
                    "İşlem iptal edildi."
                } else {
                    "Video analizi zaman aşımına uğradı."
                }));
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(e.into());
                }
            }
            if let Some(cb) = progress {
                cb(done.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
            }
            thread::sleep(Duration::from_millis(100));
        };
        #[cfg(windows)]
        drop(job);
        let status = result?;
        let err = errors.join().unwrap()?;
        if !status.success() {
            return Err(failure(&err));
        }
        Ok(data.join().unwrap()?)
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        && id.as_bytes()[0].is_ascii_digit()
}
fn track(f: &Value) -> Option<Stream> {
    let id = f["format_id"].as_str()?;
    let ext = f["ext"].as_str()?;
    if !valid_id(id)
        || !matches!(ext, "mp4" | "webm" | "m4a")
        || f["has_drm"] == true
        || !matches!(f["protocol"].as_str(), Some("https" | "m3u8_native"))
    {
        return None;
    }
    let v = f["vcodec"].as_str().filter(|s| *s != "none");
    let a = f["acodec"].as_str().filter(|s| *s != "none");
    if v.is_none() && a.is_none() {
        return None;
    }
    let height = f["height"].as_u64().unwrap_or_default() as u32;
    let width = f["width"].as_u64().unwrap_or_default();
    let fps = f["fps"].as_f64().unwrap_or_default().round() as u32;
    let kbps = f["tbr"].as_f64().unwrap_or_default().round() as u64;
    let size = f["filesize"].as_u64().unwrap_or_default();
    let codec = v.or(a)?.split('.').next()?;
    let label = if v.is_some() {
        if height == 0 {
            return None;
        }
        let audio = if a.is_some() { " + ses" } else { "" };
        let hdr = if f["dynamic_range"]
            .as_str()
            .is_some_and(|s| s.starts_with("HDR"))
        {
            " HDR"
        } else {
            ""
        };
        format!("{width}×{height} · {fps} fps · {ext} · {codec}{hdr}{audio}")
    } else {
        let lang = f["language"].as_str().unwrap_or("Ses");
        let drc = if id.ends_with("-drc") { " · DRC" } else { "" };
        format!("{lang} · {kbps} kbps · {ext} · {codec}{drc}")
    };
    Some(Stream {
        id: id.into(),
        url: None,
        ext: ext.into(),
        height,
        fps,
        bitrate: kbps.saturating_mul(1000),
        size,
        video: v.is_some(),
        audio: a.is_some(),
        label,
    })
}
pub fn formats(id: &str, cancel: &AtomicBool) -> Result<Vec<Stream>> {
    let mut cmd = command()?;
    cmd.args([
        "--skip-download",
        "--dump-single-json",
        "--no-check-formats",
    ]);
    let info: Value =
        serde_json::from_slice(&run(cmd, id, cancel, None)?).context("Biçimler okunamadı.")?;
    ensure!(
        info["id"] == id && info["is_live"] != true,
        "Video bilgileri eşleşmedi."
    );
    let mut streams: Vec<_> = info["formats"]
        .as_array()
        .context("Medya akışı bulunamadı.")?
        .iter()
        .filter_map(track)
        .collect();
    streams.sort_by_key(|s| {
        std::cmp::Reverse((
            s.height,
            s.fps,
            s.size != 0,
            !s.id.ends_with("-drc"),
            s.bitrate,
        ))
    });
    ensure!(
        !streams.is_empty(),
        "Kaydedilebilir görüntü veya ses akışı bulunamadı."
    );
    Ok(streams)
}

pub fn fetch(
    id: &str,
    stream: &Stream,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    ensure!(valid_id(&stream.id), "Geçersiz biçim.");
    let dir = dest.with_extension("parts");
    fs::create_dir(&dir)?;
    let result = (|| -> Result<()> {
        let mut cmd = command()?;
        cmd.current_dir(&dir).args([
            "--no-overwrites", "--no-simulate", "--quiet", "--newline", "--progress",
            "--progress-template",
            "download:PT:%(progress.downloaded_bytes)s:%(progress.total_bytes)s:%(progress.total_bytes_estimate)s",
            "--format", &stream.id, "--output", "media.%(ext)s",
        ]);
        run(
            cmd,
            id,
            cancel,
            Some(&|n, t| progress(n, if t == 0 { stream.size } else { t })),
        )?;
        let file = dir.join(format!("media.{}", stream.ext));
        let len = fs::metadata(&file)
            .context("İndirilen medya dosyası bulunamadı.")?
            .len();
        ensure!(len > 0, "İndirme boş dosya döndürdü.");
        let info = crate::media::probe_cancellable(&file, cancel)?;
        ensure!(
            info.video == stream.video
                && info.audio == stream.audio
                && (!stream.video || info.height == stream.height),
            "İndirilen biçim seçimle eşleşmedi."
        );
        crate::media::publish(&file, dest)?;
        progress(len, len);
        Ok(())
    })();
    // Only the private child directory created above belongs to this job.
    let _ = fs::remove_dir_all(dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_supported_tracks() {
        let mut f = serde_json::json!({"format_id":"394","protocol":"https","ext":"mp4","vcodec":"av01","acodec":"none","height":144});
        assert!(track(&f).unwrap().video);
        for id in ["best", "18+140", "-o", "1/2", ""] {
            assert!(!valid_id(id))
        }
        f["has_drm"] = true.into();
        assert!(track(&f).is_none());
        f["has_drm"] = false.into();
        f["protocol"] = "file".into();
        assert!(track(&f).is_none());
    }
}
