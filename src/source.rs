//! Public watch-page data and packaged downloader. Never persist temporary URLs.
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{
    blocking::{Client, Response},
    header::CONTENT_TYPE,
    redirect::Policy,
};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use url::Url;

#[derive(Clone, Debug)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub duration: u64,
    pub thumbnail: String,
    pub catalog: Vec<String>,
    pub sabr: bool,
    pub streams: Vec<Stream>,
    pub captions: Vec<Caption>,
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub id: String,
    pub url: Option<String>,
    pub ext: String,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u64,
    pub size: u64,
    pub video: bool,
    pub audio: bool,
    pub language: String,
    pub language_preference: i64,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct Caption {
    pub url: String,
    pub label: String,
}

#[cfg(test)]
pub fn lowest(choices: &[&Stream]) -> Option<usize> {
    choices
        .iter()
        .enumerate()
        .filter(|(_, s)| s.video && s.height > 0)
        .min_by_key(|(_, s)| {
            (
                s.height,
                if s.size == 0 { u64::MAX } else { s.size },
                s.bitrate,
            )
        })
        .map(|(index, _)| index)
}

pub fn video_id(input: &str) -> Result<String> {
    let input = input.trim();
    ensure!(
        input.len() <= 8192 && !input.contains(['\\', '\n', '\r', '\t']),
        "Geçersiz bağlantı."
    );
    let url = if input.contains("://") {
        Url::parse(input)
    } else {
        Url::parse(&format!("https://{input}"))
    }
    .context("Geçerli bir YouTube bağlantısı girin.")?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "Geçersiz bağlantı."
    );
    let path = url.path().trim_end_matches('/');
    let id = match url.host_str().unwrap_or_default() {
        "youtu.be" => path.strip_prefix('/').unwrap_or_default().to_owned(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            if path == "/watch" {
                url.query_pairs()
                    .find(|(k, _)| k == "v")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            } else {
                ["/shorts/", "/embed/", "/live/"]
                    .iter()
                    .find_map(|prefix| path.strip_prefix(prefix))
                    .unwrap_or_default()
                    .to_owned()
            }
        }
        _ => bail!("Yalnızca YouTube video bağlantıları destekleniyor."),
    };
    ensure!(
        id.len() == 11
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "Tek bir videonun bağlantısını girin."
    );
    Ok(id)
}

#[derive(Clone, Copy, PartialEq)]
enum Resource {
    Media,
    Caption,
    Thumbnail,
}

fn resource(url: &Url) -> Option<Resource> {
    #[cfg(test)]
    if url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.path() == "/sample.mp4"
    {
        return Some(Resource::Media);
    }
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match (url.host_str()?, url.path()) {
        (h, "/videoplayback") if h.ends_with(".googlevideo.com") => Some(Resource::Media),
        ("www.youtube.com" | "youtube.com", "/api/timedtext") => Some(Resource::Caption),
        ("i.ytimg.com" | "i9.ytimg.com", p)
            if p.starts_with("/vi/") || p.starts_with("/vi_webp/") =>
        {
            Some(Resource::Thumbnail)
        }
        _ => None,
    }
}

fn get(url: Url) -> Result<Response> {
    let client = Client::builder()
        .user_agent("ProTube")
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| anyhow!("Ağ istemcisi başlatılamadı."))?;
    let send = || {
        client
            .get(url.clone())
            .header("Accept-Language", "tr-TR")
            .send()
    };
    let first = send();
    let transient = match &first {
        Err(e) => e.is_timeout() || e.is_connect(),
        Ok(r) => {
            matches!(r.status().as_u16(), 500 | 502 | 503 | 504)
                && !r.headers().contains_key("Retry-After")
        }
    };
    let response = if transient {
        drop(first);
        std::thread::sleep(Duration::from_millis(450));
        send()
    } else {
        first
    }
    .map_err(|e| {
        if e.is_timeout() {
            anyhow!("Bağlantı zaman aşımına uğradı.")
        } else {
            anyhow!("YouTube bağlantısı kurulamadı.")
        }
    })?;
    match response.status().as_u16() {
        200 => Ok(response),
        code @ (401 | 403) => bail!("YouTube erişimi reddetti (HTTP {code})."),
        404 | 410 => bail!("İçerik bulunamadı veya kaldırıldı."),
        429 => bail!("YouTube istek sınırına ulaşıldı. Daha sonra tekrar deneyin."),
        300..=399 => bail!("YouTube yönlendirme istedi. Oturum ve onay sayfaları desteklenmiyor."),
        code => bail!("Sunucudan beklenmeyen yanıt geldi (HTTP {code})."),
    }
}

fn limited(response: Response, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response
        .take(max + 1)
        .read_to_end(&mut bytes)
        .context("Sunucu yanıtı okunamadı.")?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= max,
        "Yanıt boş veya çok büyük."
    );
    Ok(bytes)
}

pub fn thumbnail(url: &str) -> Result<Vec<u8>> {
    let url = Url::parse(url).context("Kapak bağlantısı geçersiz.")?;
    ensure!(
        resource(&url) == Some(Resource::Thumbnail),
        "Kapak kaynağı tanınmadı."
    );
    let response = get(url)?;
    ensure!(
        mime(&response).starts_with("image/"),
        "Kapak görseli alınamadı."
    );
    limited(response, 4 * 1024 * 1024)
}

#[cfg(test)]
pub fn analyze(input: &str) -> Result<Video> {
    analyze_cancellable(input, &AtomicBool::new(false))
}

pub fn analyze_cancellable(input: &str, cancel: &AtomicBool) -> Result<Video> {
    let id = video_id(input)?;
    let url = Url::parse(&format!("https://www.youtube.com/watch?v={id}"))
        .context("Bağlantı oluşturulamadı.")?;
    let body = limited(get(url)?, 12 * 1024 * 1024)?;
    let mut video = parse_page(
        std::str::from_utf8(&body).context("Sayfa metni okunamadı.")?,
        &id,
    )?;
    if video.streams.is_empty() || video.sabr {
        match crate::downloader::formats(&id, cancel) {
            Ok(streams) => {
                video.catalog = streams.iter().map(|s| s.label.clone()).collect();
                video.streams = streams;
            }
            Err(error) if video.streams.is_empty() => return Err(error),
            Err(_) => {}
        }
    }
    Ok(video)
}

fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or_default()
}

fn parse_page(html: &str, id: &str) -> Result<Video> {
    // Parse one JSON object. Arbitrary JS and braces in video titles must stay inert.
    let player = html
        .match_indices("ytInitialPlayerResponse")
        .take(16)
        .find_map(|(pos, key)| {
            let json = html[pos + key.len()..]
                .trim_start()
                .strip_prefix('=')?
                .trim_start();
            if !json.starts_with('{') {
                return None;
            }
            serde_json::Deserializer::from_str(json)
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .context(
            "YouTube oynatıcı verisi bulunamadı. Sayfa değişmiş veya onay gerekiyor olabilir.",
        )?;
    let status = &player["playabilityStatus"];
    let details = &player["videoDetails"];
    if details["isUpcoming"] == true {
        bail!("Planlanan yayın henüz başlamadı.");
    }
    if details["isLive"] == true
        || player.pointer("/microformat/playerMicroformatRenderer/liveBroadcastDetails/isLiveNow")
            == Some(&Value::Bool(true))
    {
        bail!("Canlı yayınlar desteklenmiyor.");
    }
    match status["status"].as_str() {
        Some("OK") => (),
        Some("LIVE_STREAM_OFFLINE") => bail!("Canlı yayın şu anda çevrimdışı."),
        Some("AGE_CHECK_REQUIRED") => {
            bail!("YouTube yaş doğrulaması istiyor. Bu videoyu ProTube üzerinden indiremiyoruz.")
        }
        Some("LOGIN_REQUIRED" | "CONTENT_CHECK_REQUIRED") => {
            let reason = status["reason"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("YouTube oturum veya içerik onayı istiyor.");
            bail!("YouTube yanıtı: {reason}. ProTube bu videoya oturumsuz erişemiyor.")
        }
        _ => bail!(
            "Video kullanılamıyor. {}",
            status["reason"].as_str().unwrap_or_default()
        ),
    }
    ensure!(
        details["videoId"] == id,
        "YouTube farklı bir video döndürdü."
    );
    let title = details["title"]
        .as_str()
        .context("Video başlığı bulunamadı.")?
        .to_owned();
    let thumbnail = details["thumbnail"]["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["url"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .as_ref()
                .and_then(resource)
                == Some(Resource::Thumbnail)
        })
        .max_by_key(|item| number(&item["width"]))
        .and_then(|item| item["url"].as_str())
        .unwrap_or_default()
        .to_owned();
    let mut streams = Vec::new();
    let mut catalog = Vec::new();
    for key in ["formats", "adaptiveFormats"] {
        for item in player["streamingData"][key]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(stream) = format_entry(item, key == "formats") {
                if !catalog.contains(&stream.label) {
                    catalog.push(stream.label.clone());
                }
                if stream.url.is_some() {
                    streams.push(stream);
                }
            }
        }
    }
    streams.sort_by_key(|s| std::cmp::Reverse((s.height, s.fps, s.bitrate)));
    let captions = player
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|track| {
            let mut url = Url::parse(track["baseUrl"].as_str()?).ok()?;
            if resource(&url) != Some(Resource::Caption) {
                return None;
            }
            if !url.query_pairs().any(|(key, _)| key == "fmt") {
                url.query_pairs_mut().append_pair("fmt", "vtt");
            }
            let name = track["name"]["simpleText"]
                .as_str()
                .or_else(|| track["languageCode"].as_str())?;
            let label = if track["kind"] == "asr"
                && !name.to_lowercase().contains("otomatik")
                && !name.to_lowercase().contains("auto-generated")
            {
                format!("{name} (otomatik)")
            } else {
                name.to_owned()
            };
            Some(Caption {
                url: url.into(),
                label,
            })
        })
        .collect();
    Ok(Video {
        id: id.to_owned(),
        title,
        channel: details["author"].as_str().unwrap_or_default().to_owned(),
        duration: number(&details["lengthSeconds"]),
        thumbnail,
        catalog,
        sabr: player["streamingData"]["serverAbrStreamingUrl"].is_string(),
        streams,
        captions,
    })
}

fn format_entry(item: &Value, combined: bool) -> Option<Stream> {
    let mime = item["mimeType"].as_str()?;
    let (video, ext) = match mime.split(';').next()? {
        "video/mp4" => (true, "mp4"),
        "video/webm" => (true, "webm"),
        "audio/mp4" => (false, "m4a"),
        "audio/webm" => (false, "webm"),
        _ => return None,
    };
    let audio =
        !video || combined || item["audioChannels"].is_number() || item["audioQuality"].is_string();
    let bitrate = number(&item["bitrate"]);
    let height = number(&item["height"]).try_into().ok()?;
    let fps = number(&item["fps"]).try_into().ok()?;
    let mut label = if video {
        let width = number(&item["width"]);
        let sound = if audio { " + ses" } else { "" };
        format!("{width}×{height} · {fps} fps · {ext}{sound}")
    } else {
        let drc = if item["isDrc"] == true { " · DRC" } else { "" };
        format!("{} kbps · {ext}{drc}", bitrate / 1000)
    };
    if let Some((_, codec)) = mime.split_once("codecs=\"") {
        label.push_str(" · ");
        label.push_str(codec.split(['.', ',', '"']).next()?);
    }
    let mut id = item["itag"].as_u64()?.to_string();
    if let Some(track) = item["audioTrack"]["id"].as_str() {
        id.push('-');
        id.push_str(track);
    }
    if item["isDrc"] == true {
        id.push_str("-drc");
    }
    let url = item["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| {
            resource(url) == Some(Resource::Media)
                && item.get("drmFamilies").is_none()
                && item.get("drmTrackType").is_none()
                && item.get("licenseInfos").is_none()
                && item.get("signatureCipher").is_none()
                && item.get("cipher").is_none()
        })
        .map(String::from);
    Some(Stream {
        id,
        url,
        ext: ext.to_owned(),
        height,
        fps,
        bitrate,
        size: number(&item["contentLength"]),
        video,
        audio,
        language: item["audioTrack"]["id"]
            .as_str()
            .and_then(|id| id.split('.').next())
            .filter(|code| !code.is_empty())
            .or_else(|| item["audioTrack"]["displayName"].as_str())
            .unwrap_or_default()
            .into(),
        language_preference: i64::from(item["audioTrack"]["audioIsDefault"] == true),
        label,
    })
}

fn mime(response: &Response) -> &str {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
}

fn expires_soon(url: &str, now: u64) -> bool {
    Url::parse(url).ok().is_some_and(|url| {
        url.query_pairs().any(|(key, value)| {
            key == "expire"
                && value
                    .parse::<u64>()
                    .is_ok_and(|t| t <= now.saturating_add(30))
        })
    })
}

fn matching_stream<'a>(fresh: &'a Video, selected: &Stream) -> Result<&'a Stream> {
    fresh
        .streams
        .iter()
        .find(|f| {
            f.id == selected.id
                && f.ext == selected.ext
                && f.height == selected.height
                && f.fps == selected.fps
                && f.video == selected.video
                && f.audio == selected.audio
                && f.language == selected.language
        })
        .context("Seçtiğin biçim artık sunulmuyor. Videoyu yeniden analiz et.")
}

pub fn download_stream(
    source: &str,
    selected: &Stream,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    let Some(url) = selected.url.as_ref() else {
        return crate::downloader::fetch(&video_id(source)?, selected, dest, cancel, progress);
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let fresh;
    let stream = if expires_soon(url, now) {
        ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
        fresh = analyze_cancellable(source, cancel)?;
        matching_stream(&fresh, selected)?
    } else {
        selected
    };
    if let Some(url) = &stream.url {
        download(url, dest, stream.size, cancel, progress)
    } else {
        crate::downloader::fetch(&video_id(source)?, stream, dest, cancel, progress)
    }
}

pub fn download(
    url: &str,
    dest: &Path,
    expected: u64,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    let url = Url::parse(url).context("Aktarım bağlantısı geçersiz.")?;
    let caption = match resource(&url) {
        Some(Resource::Caption) => true,
        Some(Resource::Media) => false,
        _ => bail!("Aktarım kaynağı tanınmadı."),
    };
    let response = get(url)?;
    let kind = mime(&response);
    ensure!(
        if caption {
            matches!(kind, "text/vtt" | "text/plain")
        } else {
            matches!(
                kind,
                "video/mp4"
                    | "audio/mp4"
                    | "video/webm"
                    | "audio/webm"
                    | "application/octet-stream"
            )
        },
        "Sunucu beklenen dosyayı göndermedi."
    );
    let total = response.content_length().unwrap_or(expected);
    ensure!(
        expected == 0 || expected == total,
        "Medya boyutu seçimle uyuşmuyor. Videoyu yeniden analiz et."
    );
    let mut file = File::create_new(dest).context("Geçici dosya oluşturulamadı.")?;
    let result = transfer(response, &mut file, total, caption, cancel, progress);
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

fn transfer(
    mut reader: impl Read,
    mut writer: impl Write,
    total: u64,
    caption: bool,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<()> {
    let max = if caption {
        32 * 1024 * 1024
    } else {
        256u64 * 1024 * 1024 * 1024
    };
    ensure!(total <= max, "Dosya boyut sınırını aşıyor.");
    let mut buf = vec![0; 128 * 1024];
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    // Validate before ffprobe sees any bytes. An HTTP 200 can still be an error page.
    let mut head = [0; 12];
    reader
        .read_exact(&mut head)
        .context("Dosya boş veya eksik geldi.")?;
    let valid = if caption {
        head.strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&head)
            .starts_with(b"WEBVTT")
    } else {
        &head[4..8] == b"ftyp" || head.starts_with(b"\x1a\x45\xdf\xa3")
    };
    ensure!(valid, "Sunucudan geçerli bir dosya alınamadı.");
    let mut reader = head.as_slice().chain(reader);
    let mut n = 0;
    let mut last = Instant::now();
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
        let len = reader.read(&mut buf).context("Aktarım kesildi.")?;
        if len == 0 {
            break;
        }
        n += len as u64;
        ensure!(
            n <= max && (total == 0 || n <= total),
            "Dosya beklenen boyutu aştı."
        );
        writer
            .write_all(&buf[..len])
            .context("Dosya yazılamadı. Disk alanını kontrol edin.")?;
        if last.elapsed() >= Duration::from_millis(100) {
            progress(n, total);
            last = Instant::now();
        }
    }
    ensure!(!cancel.load(Ordering::Relaxed), "İşlem iptal edildi.");
    ensure!(
        n > 0 && (total == 0 || n == total),
        "Dosya boş veya eksik geldi."
    );
    writer.flush().context("Dosya kaydedilemedi.")?;
    progress(n, n);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn normalize_single_video() {
        for input in [
            "https://youtu.be/jNQXAC9IVRw?si=a",
            "youtube.com/shorts/jNQXAC9IVRw",
            "https://music.youtube.com/watch?list=z&v=jNQXAC9IVRw",
            "https://m.youtube.com/watch?v=jNQXAC9IVRw&t=10",
            "https://www.youtube.com/embed/jNQXAC9IVRw",
        ] {
            assert_eq!(video_id(input).unwrap(), "jNQXAC9IVRw");
        }
        for input in [
            "https://youtube.com.evil.example/watch?v=jNQXAC9IVRw",
            "http://localhost@youtu.be/jNQXAC9IVRw",
            "file:///jNQXAC9IVRw",
            "https://youtube.com/playlist?list=abc",
            "https://youtu.be/jNQXAC9IVRw/extra",
            "https://youtube.com/watch?v=wrong",
        ] {
            assert!(video_id(input).is_err());
        }
    }

    #[test]
    fn watch_page_tracks_and_metadata() {
        let html = r#"<script>var ytInitialPlayerResponse = {
        "playabilityStatus":{"status":"OK"},
        "videoDetails":{"videoId":"jNQXAC9IVRw","title":"Test }; {","author":"A","lengthSeconds":"19"},
        "streamingData":{
            "formats":[{"itag":18,"mimeType":"video/mp4","height":360,"url":"https://r1.googlevideo.com/videoplayback?a=b\u0026c=d"}],
            "adaptiveFormats":[
              {"itag":140,"mimeType":"audio/mp4","contentLength":"900","audioTrack":{"id":"tr.4","audioIsDefault":true},"url":"https://r2.googlevideo.com/videoplayback"},
              {"itag":248,"mimeType":"video/webm","height":1080,"signatureCipher":"unused"},
              {"itag":137,"mimeType":"video/mp4","height":1080,"url":"https://r3.googlevideo.com.evil.example/videoplayback"},
              {"itag":136,"mimeType":"video/mp4","height":720,"drmFamilies":["DRM"],"url":"https://r1.googlevideo.com/videoplayback"}
            ]},
        "captions":{"playerCaptionsTracklistRenderer":{"captionTracks":[
          {"baseUrl":"https://www.youtube.com/api/timedtext?v=test","languageCode":"tr","kind":"asr"},
          {"baseUrl":"https://localhost/api/timedtext","languageCode":"en"}]}}
        }; window.unrelated = {};</script>"#;
        let v = parse_page(html, "jNQXAC9IVRw").unwrap();
        assert_eq!(v.title, "Test }; {");
        assert_eq!(v.duration, 19);
        assert_eq!(v.catalog.len(), 5);
        assert_eq!(v.streams.len(), 2);
        assert!(v.streams[0].video && v.streams[0].audio);
        assert!(v.streams[0].url.as_ref().unwrap().ends_with("?a=b&c=d"));
        assert_eq!(v.streams[1].size, 900);
        assert_eq!(v.streams[1].language, "tr");
        assert_eq!(v.streams[1].language_preference, 1);
        let mut low = v.streams[0].clone();
        low.height = 144;
        let mut small = low.clone();
        small.size = 200;
        assert_eq!(
            lowest(&[&v.streams[1], &v.streams[0], &small, &low]),
            Some(2)
        );
        assert_eq!(lowest(&[&v.streams[1]]), None);
        assert!(expires_soon("https://example.org/?expire=123", 100));
        assert!(!expires_soon("https://example.org/?expire=999", 100));
        assert_eq!(matching_stream(&v, &v.streams[1]).unwrap().size, 900);
        let mut other = v.streams[1].clone();
        other.language = "de".into();
        assert!(matching_stream(&v, &other).is_err());
        other = v.streams[1].clone();
        other.id.push_str("-de");
        assert!(matching_stream(&v, &other).is_err());
        assert!(!v.streams[1].video && v.streams[1].audio);
        assert_eq!(v.captions.len(), 1);
        assert!(v.captions[0].url.ends_with("&fmt=vtt"));
        assert!(parse_page(html, "different").is_err());
        assert!(parse_page(&html.replace("\"OK\"", "\"LOGIN_REQUIRED\""), "jNQXAC9IVRw").is_err());
        let v = parse_page(&html.replace("\"url\"", "\"missing\""), "jNQXAC9IVRw").unwrap();
        assert_eq!(v.catalog.len(), 5);
        assert!(v.streams.is_empty());
    }

    #[test]
    fn restricted_and_player_only_are_different() {
        let login = r#"ytInitialPlayerResponse = {"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Yaşınızı doğrulamak için oturum açın"}}"#;
        assert!(
            parse_page(login, "id")
                .unwrap_err()
                .to_string()
                .contains("Yaşınızı")
        );
        let public = r#"ytInitialPlayerResponse = {"playabilityStatus":{"status":"OK"},"videoDetails":{"videoId":"id","title":"Public"},"streamingData":{"serverAbrStreamingUrl":"https://example.org/","adaptiveFormats":[{"itag":137,"mimeType":"video/mp4","height":1080}]}}"#;
        let video = parse_page(public, "id").unwrap();
        assert!(video.sabr && video.streams.is_empty());
        assert_eq!(video.catalog.len(), 1);
    }

    #[test]
    #[ignore = "Read-only check of user-provided watch pages"]
    fn live_watch_checks() {
        let ids = std::env::var("PROTUBE_WATCH_TESTS")
            .expect("Provide two public IDs and one age-restricted ID, separated by commas");
        let ids: Vec<_> = ids.split(',').collect();
        assert_eq!(ids.len(), 3);
        for (i, id) in ids.into_iter().enumerate() {
            match analyze(&format!("https://www.youtube.com/watch?v={id}")) {
                Ok(v) => {
                    assert_eq!(v.id, id);
                    println!(
                        "{id} catalog={} selectable={} sabr={}",
                        v.catalog.len(),
                        v.streams.len(),
                        v.sabr
                    );
                }
                Err(e) => {
                    println!("{id}: {e}");
                    assert!(i == 2 && e.to_string().contains("Yaş"));
                }
            }
        }
    }

    #[test]
    fn http_retry_preserves_bytes_and_does_not_retry_forbidden() {
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/media", server.local_addr().unwrap())).unwrap();
        let handle = std::thread::spawn(move || {
            for status in ["503 Unavailable", "200 OK", "403 Forbidden"] {
                let (mut client, _) = server.accept().unwrap();
                let mut buf = [0; 4096];
                assert!(client.read(&mut buf).unwrap() > 0);
                write!(client,"HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: video/mp4\r\nContent-Length: 12\r\n\r\n0000ftypisom").unwrap();
            }
        });
        let mut output = Vec::new();
        transfer(
            get(url.clone()).unwrap(),
            &mut output,
            12,
            false,
            &AtomicBool::new(false),
            &|_, _| {},
        )
        .unwrap();
        assert_eq!(output, b"0000ftypisom");
        assert!(get(url).unwrap_err().to_string().contains("403"));
        handle.join().unwrap();
    }

    #[test]
    fn bounded_transfer_and_cancellation() {
        let cancel = AtomicBool::new(false);
        let mut output = Vec::new();
        let mut data = vec![42u8; 500000];
        assert!(transfer(&data[..], std::io::sink(), 0, false, &cancel, &|_, _| {}).is_err());
        data[4..8].copy_from_slice(b"ftyp");
        transfer(
            &b"WEBVTT\n\n00:00:00.010 --> 00:00:01.100\nTest\n"[..],
            std::io::sink(),
            0,
            true,
            &cancel,
            &|_, _| {},
        )
        .unwrap();
        let last = Cell::new((0, 0));
        transfer(&data[..], &mut output, 0, false, &cancel, &|n, t| {
            last.set((n, t))
        })
        .unwrap();
        assert_eq!(output, data);
        assert_eq!(last.get(), (500000, 500000));
        for total in [1, 500001] {
            assert!(
                transfer(
                    &data[..],
                    std::io::sink(),
                    total,
                    false,
                    &cancel,
                    &|_, _| {}
                )
                .is_err()
            );
        }
        assert!(transfer(&[][..], std::io::sink(), 0, true, &cancel, &|_, _| {}).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(transfer(&data[..], std::io::sink(), 0, false, &cancel, &|_, _| {}).is_err());
    }

    #[test]
    #[ignore = "Yalnızca açık izleme sayfası, medya aktarımı yok"]
    fn live_metadata() {
        let v = analyze("https://www.youtube.com/watch?v=jNQXAC9IVRw").unwrap();
        assert_eq!(v.id, "jNQXAC9IVRw");
        assert!(!v.title.is_empty());
        println!(
            "{} / {} / {} sn / {} biçim, {} seçilebilir akış, {} altyazı",
            v.title,
            v.channel,
            v.duration,
            v.catalog.len(),
            v.streams.len(),
            v.captions.len()
        );
    }
}
