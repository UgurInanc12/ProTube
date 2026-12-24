use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Session {
    pub dir: PathBuf,
    pub title: String,
    pub url: String,
    pub files: Vec<PathBuf>,
}

const MANIFEST: &str = "session.json";

#[derive(Serialize, Deserialize)]
struct Manifest {
    protube: u32,
    title: String,
    url: String,
    files: Vec<String>,
}

fn read_manifest(dir: &Path) -> Result<Option<Manifest>> {
    let path = dir.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(meta) => ensure!(meta.is_file(), "Geçersiz oturum kaydı"),
    }
    let record: Manifest =
        serde_json::from_slice(&fs::read(path)?).context("Oturum kaydı bozuk")?;
    ensure!(record.protube == 1, "Desteklenmeyen oturum kaydı");
    Ok(Some(record))
}

fn save(dir: &Path, record: &Manifest) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let tmp = dir.join(format!(".session-{}-{now}.tmp", std::process::id()));
    let file = File::create_new(&tmp).context("Geçici oturum kaydı oluşturulamadı")?;
    let result = (|| -> Result<()> {
        serde_json::to_writer_pretty(&file, record)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, dir.join(MANIFEST))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.context("Oturum kaydedilemedi")
}

fn safe_name(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .take(80)
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = cleaned.trim_matches([' ', '.']);
    let device = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.is_empty() {
        "ProTube".into()
    } else if matches!(
        device.as_str(),
        "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
    ) || device
        .strip_prefix("COM")
        .or_else(|| device.strip_prefix("LPT"))
        .is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s))
    {
        format!("_{name}")
    } else {
        name.into()
    }
}

fn candidates(dir: &Path, stem: &str, suffix: String) -> impl Iterator<Item = PathBuf> {
    let name = safe_name(stem);
    (1u64..).map(move |n| {
        if n == 1 {
            dir.join(format!("{name}{suffix}"))
        } else {
            dir.join(format!("{name} ({n}){suffix}"))
        }
    })
}

pub fn create(root: &Path, title: &str, url: &str) -> Result<Session> {
    fs::create_dir_all(root).context("Kütüphane klasörü oluşturulamadı")?;
    for dir in candidates(root, title, String::new()) {
        match fs::create_dir(&dir) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            result => result.context("Oturum klasörü oluşturulamadı")?,
        }
        let record = Manifest {
            protube: 1,
            title: title.into(),
            url: url.into(),
            files: vec![],
        };
        if let Err(e) = save(&dir, &record) {
            let _ = fs::remove_dir(&dir);
            return Err(e);
        }
        return Ok(Session {
            dir,
            title: record.title,
            url: record.url,
            files: vec![],
        });
    }
    anyhow::bail!("Boş oturum adı bulunamadı")
}

// The caller must claim the returned path with create_new or a no-clobber move.
pub fn target(dir: &Path, stem: &str, ext: &str) -> Result<PathBuf> {
    ensure!(
        (1..=12).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Geçersiz dosya uzantısı"
    );
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "Geçersiz çıktı klasörü"
    );
    for path in candidates(dir, stem, format!(".{ext}")) {
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e).context("Çıktı yolu denetlenemedi"),
            Ok(_) => continue,
        }
    }
    anyhow::bail!("Boş dosya adı bulunamadı")
}

pub fn register(dir: &Path, file: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "Geçersiz oturum klasörü"
    );
    let Some(mut record) = read_manifest(dir)? else {
        return Ok(());
    };
    ensure!(file.parent() == Some(dir), "Dosya oturum klasörü dışında");
    let meta = fs::symlink_metadata(file).context("Çıktı bulunamadı")?;
    ensure!(meta.is_file() && meta.len() > 0, "Çıktı geçersiz veya boş");
    let name = file
        .file_name()
        .and_then(|s| s.to_str())
        .context("Geçersiz dosya adı")?;
    if !record.files.iter().any(|f| f == name) {
        record.files.push(name.into());
        save(dir, &record)?;
    }
    Ok(())
}

pub fn discard_empty(dir: &Path) {
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(Some(record)) = read_manifest(dir) else {
        return;
    };
    let Ok(mut entries) = fs::read_dir(dir) else {
        return;
    };
    if record.files.is_empty()
        && entries.all(|e| e.is_ok_and(|e| e.file_name() == MANIFEST))
        && fs::remove_file(dir.join(MANIFEST)).is_ok()
    {
        let _ = fs::remove_dir(dir);
    }
}

fn output(entry: io::Result<fs::DirEntry>) -> Option<PathBuf> {
    let entry = entry.ok()?;
    let path = entry.path();
    if entry.file_name().to_string_lossy().starts_with('.') {
        return None;
    }
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "flv" | "ts" | "mpg" | "mpeg" | "3gp"
        | "mp3" | "aac" | "wav" | "ogg" | "m4a" | "flac" | "opus" | "weba" | "mka" | "vtt"
        | "srt" | "ass" | "ssa" | "lrc" | "ttml" => (),
        _ => return None,
    }
    let meta = entry.metadata().ok()?;
    (meta.is_file() && meta.len() > 0).then_some(path)
}

pub fn scan(root: &Path) -> Vec<Session> {
    let index = root.join("sessions.json");
    let legacy: serde_json::Value = fs::symlink_metadata(&index)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|_| fs::read(index).ok())
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let Ok(entries) = fs::read_dir(root) else {
        return vec![];
    };
    let mut sessions: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().ok()?.is_dir() || name == ".work" {
                return None;
            }
            let dir = entry.path();
            let mut files: Vec<_> = fs::read_dir(&dir).ok()?.filter_map(output).collect();
            if files.is_empty() {
                return None;
            }
            let (title, url, order) = if let Ok(Some(m)) = read_manifest(&dir) {
                (m.title, m.url, m.files)
            } else {
                let old = &legacy[&name];
                let title = old["title"].as_str().unwrap_or(&name);
                let url = old["url"].as_str().unwrap_or_default();
                // Old paths can refer to another machine. Only match the local basename.
                let order = old["downloaded_file"]
                    .as_str()
                    .and_then(|s| s.rsplit(['/', '\\']).next())
                    .map(String::from)
                    .into_iter()
                    .collect();
                (title.into(), url.into(), order)
            };
            files.sort();
            files.sort_by_cached_key(|file| {
                order
                    .iter()
                    .position(|f| file.file_name() == Some(f.as_ref()))
                    .unwrap_or(usize::MAX)
            });
            let recent = entry.metadata().ok().and_then(|m| m.modified().ok());
            Some((
                recent,
                Session {
                    dir,
                    title,
                    url,
                    files,
                },
            ))
        })
        .collect();
    sessions.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    sessions.into_iter().map(|(_, session)| session).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> Result<PathBuf> {
        let root = std::env::temp_dir().join(format!(
            "protube-test-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        Ok(root)
    }

    #[test]
    fn unique_names_and_safe_cleanup() -> Result<()> {
        let root = sandbox()?;
        let title = "İstanbul 🎬 /.. ";
        let a = create(&root, title, "url")?;
        let b = create(&root, title, "url")?;
        assert_ne!(a.dir, b.dir);
        assert!(scan(&root).is_empty());
        discard_empty(&b.dir);
        assert!(!b.dir.exists());
        assert_eq!(safe_name("CON.txt"), "_CON.txt");
        assert!(target(&a.dir, "test", "../exe").is_err());
        let original = target(&a.dir, "Z:/..", "mp4")?;
        assert_eq!(original.parent(), Some(a.dir.as_path()));
        fs::write(&original, b"original")?;
        discard_empty(&a.dir);
        assert!(a.dir.join(MANIFEST).is_file());
        register(&a.dir, &original)?;
        let second = target(&a.dir, "Z:/..", "mp4")?;
        assert_ne!(original, second);
        let audio = target(&a.dir, "A", "mp3")?;
        fs::write(&audio, b"audio")?;
        register(&a.dir, &audio)?;
        register(&a.dir, &audio)?;
        assert_eq!(read_manifest(&a.dir)?.unwrap().files.len(), 2);
        let loaded = scan(&root).pop().unwrap();
        assert_eq!(loaded.title, title);
        assert_eq!(loaded.url, "url");
        assert_eq!(loaded.files, [original, audio]);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn discover_moved_legacy_and_recover_from_corruption() -> Result<()> {
        let root = sandbox()?;
        let dir = root.join("old");
        fs::create_dir(&dir)?;
        let old = r#"{"old":{"title":"Title","url":"url","downloaded_file":"D:\\moved\\z.MP4"}}"#;
        let index = root.join("sessions.json");
        fs::write(&index, old)?;
        let original = dir.join("z.MP4");
        fs::write(&original, b"legacy")?;
        for name in ["audio.mp3", "cookies.txt", ".temp.mp4", "video.part"] {
            fs::write(dir.join(name), b"data")?;
        }
        fs::write(dir.join("empty.mp4"), [])?;
        register(&dir, &original)?;
        let loaded = scan(&root).pop().unwrap();
        assert_eq!(loaded.title, "Title");
        assert_eq!(loaded.files, [original, dir.join("audio.mp3")]);
        assert_eq!(fs::read_to_string(&index)?, old);
        assert!(!dir.join(MANIFEST).exists());
        fs::write(index, "{")?;
        fs::write(dir.join(MANIFEST), "{")?;
        assert_eq!(scan(&root)[0].title, "old");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
