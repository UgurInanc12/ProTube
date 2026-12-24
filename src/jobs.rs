use crate::{
    library,
    media::{self, Action},
    source::{self, Stream},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug)]
pub enum Task {
    Import(PathBuf),
    Text(String),
    Fetch {
        first: Stream,
        audio: Option<Box<Stream>>,
        silent: bool,
        extract: bool,
    },
    Local {
        input: PathBuf,
        action: Action,
    },
}

#[derive(Clone, Debug)]
pub struct Job {
    pub title: String,
    pub url: String,
    pub root: PathBuf,
    pub ext: String,
    pub task: Task,
}

pub type Stop = Arc<AtomicBool>;
pub fn stream_ext(first: &Stream, audio: Option<&Stream>) -> String {
    if let Some(other) = audio {
        if first.ext == "webm" && other.ext == "webm" {
            return "webm".into();
        }
        if first.ext == "mp4" && matches!(other.ext.as_str(), "mp4" | "m4a") {
            return "mp4".into();
        }
        return "mkv".into();
    }
    if !first.video && first.ext == "mp4" {
        "m4a".into()
    } else {
        first.ext.clone()
    }
}

fn stopped(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    Ok(())
}
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        for name in ["first", "second"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}
fn check(path: &Path, cancel: &AtomicBool, video: bool, audio: bool) -> Result<()> {
    let info = media::probe_cancellable(path, cancel)?;
    ensure!(
        info.video == video && info.audio == audio,
        "Çıktının görüntü veya ses izi seçimle eşleşmiyor."
    );
    Ok(())
}
fn fraction(n: u64, len: u64) -> f32 {
    if len > 0 {
        (n as f32 / len as f32).min(1.)
    } else {
        0.
    }
}

impl Job {
    pub fn kind(&self) -> &'static str {
        match self.task {
            Task::Import(_) => "İçe aktar",
            Task::Text(_) => "Altyazı",
            Task::Fetch { extract: true, .. } => "Ses",
            Task::Fetch {
                ref first, silent, ..
            } => {
                if silent {
                    "Sessiz video"
                } else if first.video {
                    "Video"
                } else {
                    "Ses"
                }
            }
            Task::Local { ref action, .. } => match action {
                Action::Extract { .. } => "Ses çıkar",
                Action::Remux => "Kapsayıcı",
                Action::Silent => "Sessiz video",
                _ => "Dönüştür",
            },
        }
    }
    pub fn run(&self, cancel: &AtomicBool, report: &dyn Fn(&str, f32)) -> Result<PathBuf> {
        stopped(cancel)?;
        if let Task::Local { input, action } = &self.task {
            let stem = format!(
                "{} - {}",
                input.file_stem().unwrap_or_default().to_string_lossy(),
                self.kind()
            );
            let target = library::target(&self.root, &stem, &self.ext)?;
            media::process(input, None, &target, action, cancel, &|pct| {
                report("İşleniyor", pct)
            })?;
            library::register(&self.root, &target)
                .context("Çıktı hazır ancak kütüphaneye kaydedilemedi.")?;
            return Ok(target);
        }
        let dir = library::create(&self.root, &self.title, &self.url)?.dir;
        let result = self.populate(&dir, cancel, report);
        if result.is_err() {
            library::discard_empty(&dir);
        }
        result
    }
    fn populate(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
        report: &dyn Fn(&str, f32),
    ) -> Result<PathBuf> {
        let target = library::target(dir, &self.title, &self.ext)?;
        let temp = dir.join(".work");
        fs::create_dir(&temp)?;
        let scratch = Scratch(temp);
        let primary = scratch.0.join("first");
        let secondary = scratch.0.join("second");
        let mut publish = true;
        match &self.task {
            Task::Import(file) => {
                let mut reader = fs::File::open(file)?;
                let len = reader.metadata()?.len();
                let mut out = fs::File::create_new(&primary)?;
                let mut buf = vec![0; 256 * 1024];
                let mut n = 0;
                loop {
                    stopped(cancel)?;
                    let k = reader.read(&mut buf)?;
                    if k == 0 {
                        break;
                    }
                    out.write_all(&buf[..k])?;
                    n += k as u64;
                    report("Kopyalanıyor", fraction(n, len));
                }
                ensure!(
                    n == len && len > 0,
                    "Dosya kopyalama sırasında değişti veya boş."
                );
                drop(out);
                if !matches!(self.ext.as_str(), "vtt" | "srt" | "ass") {
                    media::probe_cancellable(&primary, cancel)?;
                }
            }
            Task::Text(url) => {
                source::download(url, &primary, 0, cancel, &|n, total| {
                    report("Altyazı alınıyor", fraction(n, total))
                })?;
            }
            Task::Fetch {
                first,
                audio,
                silent,
                extract,
            } => {
                let split = audio.is_some();
                let scale = if split { 0.78 } else { 0.95 };
                source::download_stream(&self.url, first, &primary, cancel, &|n, total| {
                    report("İndiriliyor", scale * fraction(n, total))
                })?;
                stopped(cancel)?;
                if let Some(track) = audio {
                    source::download_stream(&self.url, track, &secondary, cancel, &|n, total| {
                        report("Ses alınıyor", 0.78 + 0.12 * fraction(n, total))
                    })?;
                    media::process(
                        &primary,
                        Some(&secondary),
                        &target,
                        &Action::Merge,
                        cancel,
                        &|p| report("Birleştiriliyor", 0.90 + p * 0.09),
                    )?;
                    publish = false;
                } else if *extract {
                    media::process(
                        &primary,
                        None,
                        &target,
                        &Action::Extract { bitrate_kbps: 192 },
                        cancel,
                        &|p| report("Ses çıkarılıyor", 0.95 + p * 0.04),
                    )?;
                    publish = false;
                } else if *silent && first.audio {
                    media::process(&primary, None, &target, &Action::Silent, cancel, &|p| {
                        report("Ses ayrılıyor", 0.95 + p * 0.04)
                    })?;
                    publish = false;
                } else {
                    check(&primary, cancel, first.video, first.audio)?;
                }
            }
            _ => bail!("Geçersiz işlem."),
        }
        if publish {
            stopped(cancel)?;
            media::publish(&primary, &target)?;
        }
        library::register(dir, &target).context("Dosya hazır ancak oturum kaydı başarısız.")?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn verify_video(file: &Path, height: u32, seconds: u64) -> Result<()> {
        let info = media::probe(file)?;
        ensure!(
            info.video && !info.audio && info.height == height,
            "Unexpected tracks or height"
        );
        ensure!(
            seconds > 0 && info.duration > 0. && (info.duration - seconds as f64).abs() <= 1.,
            "Unexpected duration"
        );
        let status = std::process::Command::new(
            std::env::current_exe()?
                .with_file_name("tools")
                .join("ffmpeg.exe"),
        )
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-abort_on",
            "empty_output",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(file)
        .args(["-map", "0:V:0", "-an", "-f", "null", "-"])
        .status()?;
        ensure!(status.success(), "Video decode failed");
        println!(
            "{}p {:.2}s {} bytes",
            info.height,
            info.duration,
            fs::metadata(file)?.len()
        );
        Ok(())
    }

    #[test]
    #[ignore = "Requires PROTUBE_VIDEO_TEST_URL for a permitted, video-only download"]
    fn live_lowest_video() -> Result<()> {
        let url = std::env::var("PROTUBE_VIDEO_TEST_URL")?;
        let v = source::analyze(&url)?;
        let choices: Vec<_> = v.streams.iter().filter(|s| s.video && !s.audio).collect();
        let index =
            source::lowest(&choices).context("No video-only stream. Download NOT verified.")?;
        let first = choices[index];
        let root = std::env::current_dir()?.join("target/live-media");
        let job = Job {
            root,
            title: v.title,
            url: format!("https://www.youtube.com/watch?v={}", v.id),
            ext: first.ext.clone(),
            task: Task::Fetch {
                first: first.clone(),
                audio: None,
                silent: true,
                extract: false,
            },
        };
        let file = job.run(&AtomicBool::new(false), &|_, _| {})?;
        verify_video(&file, first.height, v.duration)?;
        println!("{}", file.display());
        Ok(())
    }

    #[test]
    #[ignore = "Requires PROTUBE_AV_TEST_URL for a permitted clip with separate video and audio"]
    fn live_pair_and_extract() -> Result<()> {
        let url = std::env::var("PROTUBE_AV_TEST_URL")?;
        let v = source::analyze(&url)?;
        let choices: Vec<_> = v
            .streams
            .iter()
            .filter(|s| s.video && !s.audio && s.ext == "mp4")
            .collect();
        let first = choices[source::lowest(&choices).context("No video")?];
        let audio = v
            .streams
            .iter()
            .find(|s| !s.video && s.audio && s.ext == "m4a")
            .context("No M4A")?;
        let cancel = AtomicBool::new(false);
        let job = Job {
            root: std::env::current_dir()?.join("target/live-media"),
            title: v.title,
            url: format!("https://www.youtube.com/watch?v={}", v.id),
            ext: stream_ext(first, Some(audio)),
            task: Task::Fetch {
                first: first.clone(),
                audio: Some(Box::new(audio.clone())),
                silent: false,
                extract: false,
            },
        };
        let file = job.run(&cancel, &|_, _| {})?;
        check(&file, &cancel, true, true)?;
        let info = media::probe(&file)?;
        ensure!(
            info.height == first.height && (info.duration - v.duration as f64).abs() <= 1.,
            "Unexpected media"
        );
        let local = Job {
            root: file.parent().unwrap().into(),
            title: "test".into(),
            url: String::new(),
            ext: "mp3".into(),
            task: Task::Local {
                input: file,
                action: Action::Extract { bitrate_kbps: 192 },
            },
        };
        let mp3 = local.run(&cancel, &|_, _| {})?;
        check(&mp3, &cancel, false, true)?;
        println!(
            "{} and {}",
            info.description,
            media::probe(&mp3)?.description
        );
        Ok(())
    }
    #[test]
    fn cancelled_import_removes_only_the_unfinished_session() {
        let root = std::env::temp_dir().join(format!("protube-import-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let source = root.join("example.vtt");
        fs::write(&source, b"WEBVTT\n\n00:00:00.010 --> 00:00:01.100\nTest\n").unwrap();
        let job = Job {
            root: root.clone(),
            task: Task::Import(source.clone()),
            title: "A".into(),
            url: String::new(),
            ext: "vtt".into(),
        };
        let cancel = AtomicBool::new(false);
        assert!(
            job.run(&cancel, &|_, _| cancel.store(true, Ordering::Relaxed))
                .is_err()
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(source.is_file());
        fs::remove_file(source).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    #[ignore = "Run after packaging with the test binaries next to tools/"]
    fn packaged_media() -> Result<()> {
        let root = std::env::temp_dir().join(format!("protube-packaged-{}", std::process::id()));
        fs::create_dir(&root)?;
        let sample = root.join("sample.mp4");
        let status = std::process::Command::new(
            std::env::current_exe()?
                .with_file_name("tools")
                .join("ffmpeg.exe"),
        )
        .args([
            "-v",
            "error",
            "-nostdin",
            "-n",
            "-f",
            "lavfi",
            "-i",
            "color=size=256x144:rate=25",
            "-f",
            "lavfi",
            "-i",
            "anullsrc",
            "-t",
            "1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
        ])
        .arg(&sample)
        .status()?;
        assert!(status.success());
        let cancel = AtomicBool::new(false);
        let run = |job: Job| job.run(&cancel, &|_, _| {});
        let original = run(Job {
            root: root.clone(),
            task: Task::Import(sample.clone()),
            title: "Örnek".into(),
            url: String::new(),
            ext: "mp4".into(),
        })?;
        let local = |ext: &str, action: Action| {
            run(Job {
                root: original.parent().unwrap().into(),
                title: "test".into(),
                url: String::new(),
                ext: ext.into(),
                task: Task::Local {
                    input: original.clone(),
                    action,
                },
            })
        };
        for ext in ["mp3", "mp3", "m4a", "flac", "aac", "wav", "ogg", "opus"] {
            let p = local(ext, Action::Extract { bitrate_kbps: 192 })?;
            check(&p, &cancel, false, true)?;
        }
        for (ext, codec) in [
            ("webm", "AV1"),
            ("mp4", "H.264"),
            ("avi", "H.264"),
            ("mov", "HEVC"),
        ] {
            local(
                ext,
                Action::Convert {
                    codec: codec.into(),
                    device: "CPU".into(),
                    bitrate_kbps: 500,
                },
            )?;
        }
        local("mkv", Action::Remux)?;
        let silent = local("mp4", Action::Silent)?;
        verify_video(&silent, 144, 1)?;
        // Exercise the same HTTP, session, probing and commit path as a video-only job.
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let bytes = fs::read(&silent)?;
        let size = bytes.len() as u64;
        let server = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut client, _) = listener.accept()?;
            let mut buf = [0; 4096];
            assert!(client.read(&mut buf)? > 0);
            write!(
                client,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                bytes.len()
            )?;
            client.write_all(&bytes)
        });
        let first = Stream {
            id: "sample".into(),
            url: Some(format!("http://{address}/sample.mp4")),
            ext: "mp4".into(),
            height: 144,
            fps: 25,
            bitrate: 0,
            size,
            video: true,
            audio: false,
            language: String::new(),
            language_preference: 0,
            label: "test".into(),
        };
        let copy = run(Job {
            root: root.clone(),
            url: String::new(),
            ext: "mp4".into(),
            title: "HTTP".into(),
            task: Task::Fetch {
                first,
                audio: None,
                silent: true,
                extract: false,
            },
        })?;
        server.join().unwrap()?;
        verify_video(&copy, 144, 1)?;
        assert_eq!(fs::read(&silent)?, fs::read(&copy)?);
        fs::remove_file(&copy)?;
        fs::remove_file(copy.parent().unwrap().join("session.json"))?;
        fs::remove_dir(copy.parent().unwrap())?;
        let merged = root.join("merged.mp4");
        media::process(
            &silent,
            Some(&original),
            &merged,
            &Action::Merge,
            &cancel,
            &|_| {},
        )?;
        check(&merged, &cancel, true, true)?;
        assert_eq!(fs::read(&sample)?, fs::read(&original)?);
        let list = library::scan(&root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].files.len(), 15);
        assert_eq!(list[0].files[0], original);
        for file in &list[0].files {
            fs::remove_file(file)?;
        }
        fs::remove_file(list[0].dir.join("session.json"))?;
        fs::remove_dir(&list[0].dir)?;
        fs::remove_file(sample)?;
        fs::remove_file(merged)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
