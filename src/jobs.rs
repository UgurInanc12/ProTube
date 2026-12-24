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
        audio: Option<Stream>,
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
                source::download(url, &primary, cancel, &|n, total| {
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
                source::download(&first.url, &primary, cancel, &|n, total| {
                    report("İndiriliyor", scale * fraction(n, total))
                })?;
                stopped(cancel)?;
                if let Some(track) = audio {
                    source::download(&track.url, &secondary, cancel, &|n, total| {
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
            "color=size=320x180:rate=25",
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
