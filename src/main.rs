#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod downloader;
mod jobs;
mod library;
mod media;
mod source;
mod style;
use eframe::egui::*;
use jobs::{Job, Stop, Task};
use media::Action;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use style::*;

fn main() -> eframe::Result<()> {
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("icon");
    let viewport = ViewportBuilder::default()
        .with_inner_size([1130., 754.])
        .with_min_inner_size([880., 590.])
        .with_icon(icon);
    eframe::run_native(
        "ProTube",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    )
}

fn prefs_path() -> PathBuf {
    directories::ProjectDirs::from("", "", "ProTube")
        .map(|d| d.config_local_dir().to_owned())
        .unwrap_or_default()
        .join("settings.json")
}
#[derive(Serialize, Deserialize)]
struct Prefs {
    root: PathBuf,
    auto: bool,
    device: String,
}
impl Default for Prefs {
    fn default() -> Self {
        let user = directories::UserDirs::new();
        let base = user
            .as_ref()
            .map(|u| u.video_dir().unwrap_or(u.home_dir()))
            .unwrap_or(Path::new("."));
        Self {
            root: base.join("ProTube Sessions"),
            auto: true,
            device: "CPU".into(),
        }
    }
}
enum Msg {
    Video(u64, Result<source::Video, String>),
    Art(u64, ColorImage),
    Scan(u64, Vec<library::Session>),
    Probe(PathBuf, Result<media::Info, String>),
    Progress(String, f32),
    Done(Result<PathBuf, String>),
}
#[derive(Clone, Copy, PartialEq)]
enum Page {
    New,
    Library,
    Queue,
    Settings,
}
struct Row {
    job: Job,
    result: Result<PathBuf, String>,
}
struct Active {
    job: Job,
    stop: Stop,
    status: String,
    pct: f32,
}
const INPUTS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "flv", "ts", "mpg", "mpeg", "3gp", "mp3", "aac",
    "wav", "ogg", "m4a", "flac", "opus", "weba", "mka", "vtt", "srt", "ass",
];
#[derive(Default)]
struct AudioChoice {
    language: usize,
    quality: usize,
}

fn languages<'a>(tracks: &[&'a source::Stream]) -> Vec<&'a str> {
    let mut codes: Vec<_> = tracks.iter().map(|s| s.language.as_str()).collect();
    codes.sort_unstable();
    codes.dedup();
    let preferred = tracks.iter().min_by_key(|s| {
        (
            std::cmp::Reverse(s.language_preference),
            s.language.is_empty(),
        )
    });
    if let Some(track) = preferred {
        codes.sort_by_key(|&code| code != track.language);
    }
    codes
}

impl AudioChoice {
    fn select<'a>(
        &mut self,
        ui: &mut Ui,
        tracks: &[&'a source::Stream],
        width: f32,
        automatic: impl FnOnce(&[&'a source::Stream]) -> &'a source::Stream,
    ) -> &'a source::Stream {
        let codes = languages(tracks);
        let left = 116.;
        let right = width - left - ui.spacing().item_spacing.x;
        ui.horizontal(|ui| {
            let label = ui.label(muted("Ses dili"));
            ui.add_space(left - label.rect.width());
            ui.label(muted(if tracks[0].video {
                "Kaynak video"
            } else {
                "Ses kalitesi"
            }));
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.y = 4.;
            let old = self.language;
            ComboBox::from_id_salt("audio_language")
                .width(left)
                .height(340.)
                .truncate()
                .show_index(ui, &mut self.language, codes.len(), |i| {
                    if codes[i].is_empty() {
                        "Belirsiz".into()
                    } else {
                        codes[i].to_ascii_uppercase()
                    }
                });
            if old != self.language {
                self.quality = 0;
            }
            let options: Vec<_> = tracks
                .iter()
                .copied()
                .filter(|s| s.language == codes[self.language])
                .collect();
            ComboBox::from_id_salt("audio")
                .width(right)
                .height(340.)
                .truncate()
                .show_index(ui, &mut self.quality, options.len() + 1, |i| {
                    if i == 0 {
                        "Otomatik"
                    } else {
                        &options[i - 1].label
                    }
                });
            if self.quality == 0 {
                automatic(&options)
            } else {
                options[self.quality - 1]
            }
        })
        .inner
    }
}

fn compatible_audio<'a>(
    options: &[&'a source::Stream],
    video: &source::Stream,
) -> &'a source::Stream {
    options
        .iter()
        .copied()
        .find(|s| jobs::stream_ext(video, Some(s)) == video.ext)
        .unwrap_or(options[0])
}

struct App {
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    ctx: Context,
    page: Page,
    prefs: Prefs,
    session_list: Vec<library::Session>,
    scan_id: u64,
    search: String,
    url: String,
    gen_id: u64,
    loading: bool,
    analysis_stop: Stop,
    video: Option<source::Video>,
    art: Option<TextureHandle>,
    error: String,
    due: Option<Instant>,
    focus: bool,
    mode: usize,
    primary: usize,
    audio: AudioChoice,
    caption: usize,
    queue: VecDeque<Job>,
    active: Option<Active>,
    history: VecDeque<Row>,
    paused: bool,
    file: Option<PathBuf>,
    info: Option<Result<media::Info, String>>,
    op: usize,
    format: String,
    codec: String,
    rate: u32,
    arate: u32,
    notice: String,
    closing: bool,
    close_confirmed: bool,
}
fn spawn(ctx: &Context, tx: &mpsc::Sender<Msg>, f: impl FnOnce() -> Msg + Send + 'static) {
    let tx = tx.clone();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let _ = tx.send(f());
        ctx.request_repaint();
    });
}
fn open(path: &Path) {
    if path.exists() {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }
}
fn cover(url: &str) -> Option<ColorImage> {
    let bytes = source::thumbnail(url).ok()?;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(4096);
    lim.max_image_height = Some(4096);
    let mut reader = reader;
    reader.limits(lim);
    let pic = reader.decode().ok()?.thumbnail(480, 270).to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [pic.width() as usize, pic.height() as usize],
        pic.as_raw(),
    ))
}
impl App {
    fn new(ctx: &Context) -> Self {
        setup(ctx);
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            tx,
            rx,
            ctx: ctx.clone(),
            page: Page::New,
            prefs: fs::read(prefs_path())
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default(),
            session_list: vec![],
            scan_id: 0,
            search: String::new(),
            url: String::new(),
            gen_id: 0,
            loading: false,
            analysis_stop: Arc::new(AtomicBool::new(false)),
            video: None,
            art: None,
            error: String::new(),
            due: None,
            focus: true,
            mode: 0,
            primary: 0,
            audio: AudioChoice::default(),
            caption: 0,
            queue: VecDeque::new(),
            active: None,
            history: VecDeque::new(),
            paused: false,
            file: None,
            info: None,
            op: 0,
            format: "mp4".into(),
            codec: "H.264".into(),
            rate: 8000,
            arate: 192,
            notice: String::new(),
            closing: false,
            close_confirmed: false,
        };
        app.scan();
        if let Some(input) = std::env::args_os().nth(1) {
            let path = PathBuf::from(&input);
            if path.is_file() {
                app.import(path);
            } else if let Some(s) = input.to_str() {
                app.url = s.to_string();
                app.analyze();
            }
        }
        app
    }
    fn save(&mut self) {
        let path = prefs_path();
        if let Err(e) = fs::create_dir_all(path.parent().unwrap())
            .and_then(|_| fs::write(&path, serde_json::to_vec_pretty(&self.prefs)?))
        {
            self.notice = format!("Ayarlar kaydedilemedi. {e}");
        }
    }
    fn scan(&mut self) {
        self.scan_id += 1;
        let id = self.scan_id;
        let root = self.prefs.root.clone();
        spawn(&self.ctx, &self.tx, move || {
            Msg::Scan(id, library::scan(&root))
        });
    }
    fn reset_video(&mut self) {
        self.analysis_stop.store(true, Ordering::Relaxed);
        self.gen_id += 1;
        self.video = None;
        self.loading = false;
        self.art = None;
        self.error.clear();
        self.due = None;
    }
    fn analyze(&mut self) {
        self.reset_video();
        if self.url.trim().is_empty() {
            self.error = "Bir YouTube bağlantısı yapıştır.".into();
            return;
        }
        let id = self.gen_id;
        let input = self.url.trim().to_owned();
        self.loading = true;
        self.analysis_stop = Arc::new(AtomicBool::new(false));
        let stop = self.analysis_stop.clone();
        spawn(&self.ctx, &self.tx, move || {
            Msg::Video(
                id,
                source::analyze_cancellable(&input, &stop).map_err(|e| e.to_string()),
            )
        });
    }
    fn show_file(&mut self, path: PathBuf) {
        self.page = Page::Library;
        self.file = Some(path.clone());
        self.info = None;
        self.op = 0;
        self.format = "mp4".into();
        if matches!(
            extension(&path).as_str(),
            "srt" | "vtt" | "ass" | "ttml" | "ssa" | "lrc"
        ) {
            self.info = Some(Err("Altyazı dosyası • Klasörde görüntüleyebilirsin.".into()));
            return;
        }
        spawn(&self.ctx, &self.tx, move || {
            let info = media::probe(&path).map_err(|e| e.to_string());
            Msg::Probe(path, info)
        });
    }
    fn import(&mut self, file: PathBuf) {
        let ext = extension(&file);
        if !file.is_file() || !INPUTS.contains(&ext.as_str()) {
            self.notice = "Desteklenen bir video, ses veya altyazı dosyası seç.".into();
            return;
        }
        self.enqueue(Job {
            title: file
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            root: self.prefs.root.clone(),
            url: String::new(),
            ext,
            task: Task::Import(file),
        });
    }
    fn browse(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter("Medya", INPUTS)
            .pick_files()
        {
            for file in files {
                self.import(file)
            }
        }
    }
    fn enqueue(&mut self, job: Job) {
        self.queue.push_back(job);
        self.page = Page::Queue;
        self.ctx.request_repaint();
    }
    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Video(id, res) if id == self.gen_id => {
                    self.loading = false;
                    match res {
                        Ok(v) => {
                            let url = v.thumbnail.clone();
                            if !url.is_empty() {
                                let tx = self.tx.clone();
                                let ctx = self.ctx.clone();
                                thread::spawn(move || {
                                    if let Some(pic) = cover(&url) {
                                        let _ = tx.send(Msg::Art(id, pic));
                                        ctx.request_repaint()
                                    }
                                });
                            }
                            self.mode = if v.streams.iter().any(|s| s.video) {
                                0
                            } else if v.streams.iter().any(|s| s.audio) {
                                2
                            } else {
                                3
                            };
                            self.primary = 0;
                            self.audio = AudioChoice::default();
                            self.caption = 0;
                            self.video = Some(v);
                        }
                        Err(e) => self.error = e,
                    }
                }
                Msg::Art(id, pic) if id == self.gen_id => {
                    self.art = Some(self.ctx.load_texture("cover", pic, TextureOptions::LINEAR))
                }
                Msg::Scan(id, list) if id == self.scan_id => self.session_list = list,
                Msg::Probe(p, info) if Some(&p) == self.file.as_ref() => {
                    if let Ok(i) = &info
                        && !i.video
                    {
                        self.op = 1;
                        self.format = "mp3".into();
                    }
                    self.info = Some(info)
                }
                Msg::Progress(status, pct) => {
                    if let Some(a) = self.active.as_mut() {
                        a.status = status;
                        a.pct = pct.clamp(0., 0.999)
                    }
                }
                Msg::Done(result) => {
                    if let Some(a) = self.active.take() {
                        self.history.push_front(Row { job: a.job, result });
                        self.history.truncate(50);
                        self.scan();
                    }
                    if self.close_confirmed {
                        self.ctx.send_viewport_cmd(ViewportCommand::Close);
                    } else if self.queue.is_empty() {
                        self.closing = false;
                    }
                }
                _ => (),
            }
        }
        if self.active.is_none()
            && !self.paused
            && !self.closing
            && let Some(job) = self.queue.pop_front()
        {
            let stop = Arc::new(AtomicBool::new(false));
            self.active = Some(Active {
                job: job.clone(),
                stop: stop.clone(),
                status: "Hazırlanıyor".into(),
                pct: 0.,
            });
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            spawn(&self.ctx, &self.tx, move || {
                let last = std::cell::Cell::new(Instant::now() - Duration::from_secs(1));
                let res = job
                    .run(&stop, &|label, pct| {
                        if last.get().elapsed() >= Duration::from_millis(80) {
                            last.set(Instant::now());
                            let _ = tx.send(Msg::Progress(label.to_owned(), pct));
                            ctx.request_repaint()
                        }
                    })
                    .map_err(|e| format!("{e:#}"));
                Msg::Done(res)
            });
        }
    }
    fn sidebar(&mut self, ui: &mut Ui) {
        ui.set_min_width(166.);
        ui.add_space(12.);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(38., 38.), Sense::hover());
            ui.painter().rect_filled(r, 12, AQUA);
            play(ui.painter(), r.center(), 25., Color32::from_rgb(15, 35, 53));
            ui.label(text("ProTube", 24., INK));
        });
        ui.add_space(38.);
        let count = self.queue.len() + usize::from(self.active.is_some());
        for (i, (page, title)) in [
            (Page::New, "Yeni indirme"),
            (Page::Library, "Kütüphane"),
            (Page::Queue, "Kuyruk"),
            (Page::Settings, "Ayarlar"),
        ]
        .into_iter()
        .enumerate()
        {
            let title = if page == Page::Queue && count > 0 {
                format!("{title}  ·  {count}")
            } else {
                title.into()
            };
            if nav(ui, i, &title, page == self.page) {
                self.page = page;
                if page == Page::Library {
                    self.file = None;
                    self.scan();
                }
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(9.);
            if let Some(a) = &self.active {
                ui.add(ProgressBar::new(a.pct).fill(AQUA).desired_height(5.));
                ui.add(Label::new(muted(&a.job.title)).truncate());
                ui.label(text(&a.status, 15., AQUA));
            } else {
                ui.label(muted("Yerel çalışma alanı"));
                ui.label(text("●   Hazır", 15., AQUA));
            }
        });
    }
    fn home(&mut self, ui: &mut Ui) {
        let detailed = self.video.is_some();
        if !detailed {
            ui.add_space(10.);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 145.), Sense::hover());
            orbit(ui.painter(), pos2(r.right() - 113., r.center().y), 60.);
            let left = r.left_center() - vec2(0., 40.);
            ui.painter().text(
                left,
                Align2::LEFT_CENTER,
                "YENİ İNDİRME",
                FontId::proportional(14.),
                AQUA,
            );
            ui.painter().text(
                left + vec2(0., 40.),
                Align2::LEFT_CENTER,
                "Ne indirmek istersin?",
                FontId::new(
                    if r.width() > 700. { 36. } else { 30. },
                    FontFamily::Name("semibold".into()),
                ),
                INK,
            );
            ui.painter().text(
                left + vec2(0., 83.),
                Align2::LEFT_CENTER,
                "Video, Shorts veya YouTube Music bağlantısı yapıştır.",
                FontId::proportional(16.),
                DIM,
            );
        }
        let mut start = false;
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let width = ui.available_width() - 140.;
                let mut changed = false;
                Frame::NONE
                    .fill(Color32::from_black_alpha(78))
                    .corner_radius(11)
                    .inner_margin(Margin::symmetric(12, 4))
                    .show(ui, |ui| {
                        let res = ui.add_sized(
                            [width - 24., 36.],
                            TextEdit::singleline(&mut self.url)
                                .frame(false)
                                .vertical_align(Align::Center)
                                .hint_text("https://www.youtube.com/watch?v=…"),
                        );
                        if self.focus || ui.input(|i| i.modifiers.command && i.key_pressed(Key::L))
                        {
                            res.request_focus();
                            self.focus = false;
                        }
                        changed = res.changed();
                        start = res.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    });
                if changed {
                    self.reset_video();
                    if self.prefs.auto && !self.url.trim().is_empty() {
                        self.due = Some(Instant::now() + Duration::from_millis(550));
                    }
                }
                if self.loading {
                    if ui.button("Vazgeç").clicked() {
                        self.reset_video();
                    }
                } else if primary(ui, "Analiz et") {
                    start = true;
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Dosya aç")
                    .on_hover_text("Bilgisayarından kütüphaneye kopyala")
                    .clicked()
                {
                    self.browse();
                }
                if !self.url.is_empty() && ui.button("Temizle").clicked() {
                    self.url.clear();
                    self.reset_video();
                    self.focus = true;
                }
                if self.loading {
                    ui.spinner();
                    ui.label(muted("Video bilgileri alınıyor…"));
                } else if self.url.is_empty() {
                    ui.label(muted("veya yerel dosyaları pencereye sürükle"));
                }
            });
            if !self.error.is_empty() {
                ui.colored_label(WARN, &self.error);
                if let Ok(id) = source::video_id(&self.url) {
                    ui.hyperlink_to(
                        "YouTube’da aç ↗",
                        format!("https://www.youtube.com/watch?v={id}"),
                    );
                }
            }
        });
        if let Some(due) = self.due {
            if Instant::now() >= due {
                start = true
            } else {
                ui.ctx()
                    .request_repaint_after(due.saturating_duration_since(Instant::now()));
            }
        }
        if start {
            self.analyze();
        }
        ui.add_space(12.);
        if self.video.is_some() {
            self.result(ui);
        } else {
            ui.horizontal(|ui| {
                ui.label(text("Son oturumlar", 21., INK));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link("Tümünü gör  →").clicked() {
                        self.page = Page::Library;
                        self.file = None;
                    }
                });
            });
            self.cards(ui, 3);
        }
    }

    fn result(&mut self, ui: &mut Ui) {
        let Some(v) = self.video.as_ref() else { return };
        let mut add = None;
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let url = format!("https://www.youtube.com/watch?v={}", v.id);
            ui.horizontal(|ui| {
                if let Some(art) = &self.art {
                    ui.add(
                        Image::new(art)
                            .fit_to_exact_size(vec2(166., 94.))
                            .corner_radius(10),
                    );
                }
                ui.vertical(|ui| {
                    ui.add(Label::new(text(&v.title, 20., INK)).truncate())
                        .on_hover_text(&v.title);
                    ui.label(muted(format!(
                        "{}    ·    {}:{:02}    ·    {} biçim",
                        v.channel,
                        v.duration / 60,
                        v.duration % 60,
                        v.catalog.len()
                    )));
                    ui.hyperlink_to("YouTube’da aç  ↗", &url);
                });
            });
            if v.streams.is_empty() {
                ui.colored_label(
                    WARN,
                    if v.sabr {"YouTube bu videoyu oynatıcı akışıyla (SABR) sunuyor. ProTube henüz bu akışı kaydedemiyor."}else{"YouTube bu video için doğrudan indirilebilir görüntü veya ses sunmadı."},
                );
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to(
                        "Kendi videolarını Studio’dan indir ↗",
                        "https://studio.youtube.com/",
                    );
                    ui.label(muted("İndirdiğin dosyayı buraya sürükleyebilirsin."));
                });
                ui.collapsing("Oynatıcıdaki biçimler", |ui| {
                    for entry in &v.catalog {
                        ui.label(muted(entry));
                    }
                });
            }
            let audio: Vec<_> = v.streams.iter().filter(|s| s.audio && !s.video).collect();
            let combined_audio = audio.is_empty() && v.streams.iter().any(|s| s.video && s.audio);
            let has_video = v.streams.iter().any(|s| s.video);
            let available = [
                v.streams
                    .iter()
                    .any(|s| s.video && (s.audio || !audio.is_empty())),
                has_video,
                !audio.is_empty() || combined_audio,
                !v.captions.is_empty(),
            ];
            if !available[self.mode]
                && let Some(n) = available.iter().position(|v| *v)
            {
                self.mode = n;
            }
            ui.horizontal_wrapped(|ui| {
                for (i, label) in ["Video + ses", "Sessiz video", "Yalnız ses", "Altyazı"]
                    .iter()
                    .enumerate()
                {
                    if available[i] && chip(ui, label, self.mode == i) {
                        self.mode = i;
                        self.primary = 0;
                    }
                }
            });
            let job = |ext: String, task| Job {
                title: v.title.clone(),
                root: self.prefs.root.clone(),
                url: url.clone(),
                ext,
                task,
            };
            if self.mode == 3 {
                if !v.captions.is_empty() {
                    ComboBox::from_id_salt("caption").width(300.).show_index(
                        ui,
                        &mut self.caption,
                        v.captions.len(),
                        |i| &v.captions[i].label,
                    );
                    if primary(ui, "VTT indir") {
                        add = Some(job(
                            "vtt".into(),
                            Task::Text(v.captions[self.caption].url.clone()),
                        ))
                    }
                }
                return;
            }
            let extract = self.mode == 2 && combined_audio;
            let width = ui.available_width().min(490.);
            let (first, second) = if combined_audio && self.mode != 1 {
                if extract {
                    ui.label(muted("Ayrı ses akışı yok. Video indirilip yalnızca MP3 kaydedilecek."));
                }
                let combined: Vec<_> = v.streams.iter().filter(|s| s.video && s.audio).collect();
                let source = self.audio.select(ui, &combined, width, |options| {
                    if extract { options[options.len() - 1] } else { options[0] }
                });
                (source, None)
            } else if self.mode == 2 {
                (self.audio.select(ui, &audio, width, |options| options[0]), None)
            } else {
                let choices: Vec<_> = v.streams.iter().filter(|s| s.video).collect();
                if choices.is_empty() { return; }
                ComboBox::from_id_salt("quality").width(width).show_index(
                    ui, &mut self.primary, choices.len(),
                    |i| choices[i].label.trim_end_matches(" + ses"),
                );
                let first = choices[self.primary];
                // Merge maps only the video from the first input, even if it has embedded audio.
                let second = (self.mode == 0).then(|| {
                    self.audio.select(ui, &audio, width, |options| compatible_audio(options, first))
                });
                (first, second)
            };
            let ext = if extract {
                "mp3".into()
            } else {
                jobs::stream_ext(first, second)
            };
            let size = if first.size > 0 && second.is_none_or(|s| s.size > 0) {
                format!(
                    "{:.1} MB",
                    first.size.saturating_add(second.map_or(0, |s| s.size)) as f64 / 1e6
                )
            } else {
                "Boyut bilinmiyor".into()
            };
            ui.horizontal(|ui| {
                if primary(ui, "İndir") {
                    add = Some(job(
                        ext.clone(),
                        Task::Fetch {
                            first: first.clone(),
                            audio: second.cloned().map(Box::new),
                            silent: self.mode == 1,
                            extract,
                        },
                    ))
                }
                ui.label(muted(format!(
                    "{}  ·  {}  ·  İz {}",
                    ext.to_uppercase(),
                    size,
                    first.id
                )));
            });
        });
        if let Some(job) = add {
            self.enqueue(job)
        }
    }
    fn cards(&mut self, ui: &mut Ui, limit: usize) {
        let filtered = self.search.to_lowercase();
        let mut selected = None;
        let mut any = false;
        for session in self
            .session_list
            .iter()
            .filter(|s| limit == 3 || s.title.to_lowercase().contains(&filtered))
            .take(limit)
        {
            any = true;
            let file = &session.files[0];
            let ext = extension(file).to_uppercase();
            let (r, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), 74.), Sense::click());
            let p = ui.painter();
            p.rect(
                r,
                15,
                glass(if response.hovered() { 24 } else { 11 }),
                Stroke::new(1_f32, glass(26)),
                StrokeKind::Inside,
            );
            let c = pos2(r.left() + 45., r.center().y);
            p.rect_filled(
                Rect::from_center_size(c, vec2(57., 39.)),
                9,
                LILAC.gamma_multiply(0.13),
            );
            p.text(
                c,
                Align2::CENTER_CENTER,
                ext,
                FontId::proportional(13.),
                LILAC,
            );
            let pos = pos2(r.left() + 90., c.y);
            let clip = p.with_clip_rect(p.clip_rect().intersect(r.shrink2(vec2(44., 0.))));
            clip.text(
                pos - vec2(0., 11.),
                Align2::LEFT_CENTER,
                &session.title,
                FontId::new(16., FontFamily::Name("semibold".into())),
                INK,
            );
            clip.text(
                pos + vec2(0., 13.),
                Align2::LEFT_CENTER,
                format!(
                    "{} dosya   ·   {}",
                    session.files.len(),
                    if session.url.is_empty() {
                        "Yerel dosya"
                    } else {
                        "YouTube"
                    }
                ),
                FontId::proportional(13.),
                DIM,
            );
            p.text(
                pos2(r.right() - 24., c.y),
                Align2::CENTER_CENTER,
                "›",
                FontId::proportional(24.),
                AQUA,
            );
            if response.on_hover_text(&session.title).clicked() {
                selected = Some(file.clone());
            }
        }
        if let Some(file) = selected {
            self.show_file(file);
        }
        if !any {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(10.);
                    let (r, _) = ui.allocate_exact_size(vec2(54., 46.), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(
                        Rect::from_min_size(r.min + vec2(0., 4.), vec2(24., 17.)),
                        5,
                        LILAC.gamma_multiply(0.8),
                    );
                    p.rect_filled(
                        Rect::from_min_size(r.min + vec2(0., 10.), vec2(54., 33.)),
                        6,
                        Color32::from_rgb(103, 93, 164),
                    );
                    p.rect(
                        Rect::from_min_size(r.min + vec2(0., 16.), vec2(54., 28.)),
                        6,
                        LILAC.gamma_multiply(0.58),
                        Stroke::new(1_f32, glass(90)),
                        StrokeKind::Inside,
                    );
                    ui.label(text(
                        if self.session_list.is_empty() {
                            "Kütüphanen henüz boş"
                        } else {
                            "Sonuç bulunamadı"
                        },
                        18.,
                        INK,
                    ));
                    ui.label(muted(if self.session_list.is_empty() {
                        "İndirmelerin ve içe aktardığın dosyalar burada görünecek."
                    } else {
                        "Başka bir başlıkla ara."
                    }));
                    if ui.link("Kütüphane klasörü seç").clicked() {
                        self.folder();
                    }
                    ui.add_space(10.);
                });
            });
        }
    }
    fn folder(&mut self) {
        if let Some(root) = rfd::FileDialog::new()
            .set_title("Oturumları içeren ana klasörü seç")
            .pick_folder()
        {
            self.prefs.root = root;
            self.file = None;
            self.search.clear();
            self.session_list.clear();
            self.scan();
            self.save();
        }
    }
    fn library(&mut self, ui: &mut Ui) {
        if let Some(file) = self.file.clone() {
            if ui.link("←   Kütüphaneye dön").clicked() {
                self.file = None;
                return;
            }
            let Some(dir) = file.parent() else { return };
            let mut next = None;
            if let Some(s) = self.session_list.iter().find(|s| s.dir == dir) {
                ui.add(Label::new(text(&s.title, 24., INK)).truncate())
                    .on_hover_text(&s.title);
                if s.files.len() > 1 {
                    ComboBox::from_id_salt("file")
                        .width(ui.available_width() - 30.)
                        .selected_text(file.file_name().unwrap_or_default().to_string_lossy())
                        .show_ui(ui, |ui| {
                            for f in &s.files {
                                if ui
                                    .selectable_label(
                                        f == &file,
                                        f.file_name().unwrap_or_default().to_string_lossy(),
                                    )
                                    .clicked()
                                {
                                    next = Some(f.clone());
                                }
                            }
                        });
                }
            } else {
                ui.label(text(
                    file.file_name().unwrap_or_default().to_string_lossy(),
                    20.,
                    INK,
                ));
            }
            if let Some(p) = next {
                self.show_file(p);
                return;
            }
            ui.horizontal(|ui| {
                if ui.button("Klasörü aç").clicked() {
                    open(dir);
                }
                if ui.button("Dosyayı aç").clicked() {
                    open(&file);
                }
            });
            let info = match &self.info {
                Some(Ok(info)) => info,
                Some(Err(e)) => {
                    ui.colored_label(WARN, e);
                    return;
                }
                None => {
                    ui.spinner();
                    return;
                }
            };
            ui.label(muted(&info.description))
                .on_hover_text(format!("{} × {}", info.width, info.height));
            let video = info.video;
            let audio = info.audio;
            let mut new_job = None;
            panel().show(ui,|ui|{
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui|{
                for (i,label) in ["Dönüştür","Ses çıkar","Kapsayıcı değiştir","Sesi kaldır"].iter().enumerate(){
                    if [video,audio,video,video&&audio][i] && chip(ui,label,self.op==i){
                        self.op=i;
                        self.format=match i{1=>"mp3",2|3=>"mkv",_=>"mp4"}.into();
                    }
                }
            });
            let formats:&[&str]=if self.op==1{&["mp3","m4a","aac","flac","wav","ogg","opus"]}else{&["mp4","mkv","mov","webm","avi"]};
            ui.horizontal_wrapped(|ui|{
                for fmt in formats{
                    if chip(ui,&fmt.to_uppercase(),self.format==*fmt){self.format=(*fmt).into();}
                }
            });
            let action=match self.op{
                0=>{
                    let codecs:Vec<_>=["H.264","HEVC","AV1"].into_iter().filter(|c|media::compatible(&self.format,c)).collect();
                    if !codecs.contains(&self.codec.as_str()){self.codec=codecs[0].to_owned();}
                    ui.horizontal_wrapped(|ui|{
                        choose(ui,"Kodek",&mut self.codec,&codecs);
                        choose(ui,"Cihaz",&mut self.prefs.device,&["CPU","NVENC","AMF","QSV"]);
                    });
                    ui.add(Slider::new(&mut self.rate,200..=100_000).logarithmic(true).suffix(" kbps").text("Video bit hızı"));
                    if self.prefs.device!="CPU"{ui.label(muted("Donanım desteği gerekir. Cihaz hata verirse CPU seç."));}
                    Action::Convert{codec:self.codec.clone(),device:self.prefs.device.clone(),bitrate_kbps:self.rate}
                }
                1=>{
                    if !matches!(self.format.as_str(),"wav"|"flac"){ui.add(Slider::new(&mut self.arate,32..=320).suffix(" kbps").text("Ses bit hızı"));}
                    Action::Extract{bitrate_kbps:self.arate}
                }
                2=>{ui.label(muted("İzler yeniden kodlanmaz. Seçilen biçim kaynak kodeklerini desteklemeli."));Action::Remux}
                _=>{ui.label(muted("Görüntü yeniden kodlanmadan kopyalanır."));Action::Silent}
            };
            ui.separator();
            ui.horizontal_wrapped(|ui|{
                if primary(ui,"Kuyruğa ekle"){
                    new_job=Some(Job{root:dir.to_owned(),title:file.file_name().unwrap_or_default().to_string_lossy().into(),url:String::new(),ext:self.format.clone(),task:Task::Local{input:file.clone(),action}});
                }
                ui.label(muted("Yeni dosya aynı oturuma eklenir."));
            });
        });
            if let Some(job) = new_job {
                self.enqueue(job);
            }
        } else {
            ui.label(text("Kütüphane", 30., INK));
            ui.horizontal(|ui| {
                ui.add_sized(
                    [ui.available_width() - 243., 38.],
                    TextEdit::singleline(&mut self.search).hint_text("Oturumlarda ara"),
                );
                if ui.button("Yenile").clicked() {
                    self.scan();
                }
                if primary(ui, "Dosya aç") {
                    self.browse();
                }
            });
            self.cards(ui, usize::MAX);
        }
    }
    fn queue(&mut self, ui: &mut Ui) {
        ui.label(text("Kuyruk", 30., INK));
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.paused {
                    "Sırayı sürdür"
                } else {
                    "Sırayı beklet"
                })
                .on_hover_text("Devam eden iş tamamlandıktan sonra durur")
                .clicked()
            {
                self.paused = !self.paused;
            }
            if !self.history.is_empty()
                && ui
                    .button("Geçmişi temizle")
                    .on_hover_text("Dosyalar korunur")
                    .clicked()
            {
                self.history.clear();
            }
        });
        if let Some(a) = &self.active {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(text(&a.job.title, 18., INK));
                ui.add(
                    ProgressBar::new(a.pct)
                        .desired_width(ui.available_width())
                        .fill(AQUA)
                        .desired_height(8.),
                );
                ui.horizontal(|ui| {
                    if a.stop.load(Ordering::Relaxed) {
                        ui.label("İptal ediliyor…");
                    } else {
                        ui.label(format!("{}   %{:.0}", a.status, (a.pct * 100.).floor()));
                        if ui.button("İptal et").clicked() {
                            a.stop.store(true, Ordering::Relaxed);
                        }
                    }
                });
            });
        }
        let mut remove = None;
        for (i, job) in self.queue.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Kaldır").clicked() {
                    remove = Some(i);
                }
                ui.label(muted(format!("{}   ·   {}", job.kind(), job.title)));
            });
        }
        if let Some(i) = remove {
            self.queue.remove(i);
        }
        let mut retry = None;
        let mut selected = None;
        for row in &self.history {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    Label::new(text(
                        format!("{}   ·   {}", row.job.kind(), row.job.title),
                        16.,
                        INK,
                    ))
                    .truncate(),
                );
                match &row.result {
                    Ok(p) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(AQUA, "Tamamlandı");
                            if ui.button("Oturumu aç").clicked() {
                                selected = Some(p.clone());
                            }
                            if ui.button("Klasörü aç").clicked()
                                && let Some(dir) = p.parent()
                            {
                                open(dir);
                            }
                        });
                    }
                    Err(e) => {
                        ui.colored_label(WARN, e);
                        if ui.button("Yeniden dene").clicked() {
                            retry = Some(row.job.clone());
                        }
                    }
                }
            });
        }
        if let Some(job) = retry {
            self.enqueue(job);
        }
        if let Some(file) = selected {
            self.show_file(file);
        }
        if self.history.is_empty() && self.active.is_none() && self.queue.is_empty() {
            ui.label(muted(
                "Bekleyen iş yok. Yeni bir bağlantı veya yerel dosya ekleyebilirsin.",
            ));
        }
    }
    fn settings(&mut self, ui: &mut Ui) {
        ui.label(text("Ayarlar", 30., INK));
        panel().show(ui,|ui|{
        ui.set_width(ui.available_width());
        ui.label(text("Kütüphane klasörü",18.,INK));
        ui.label(muted(self.prefs.root.display().to_string()));
        ui.horizontal(|ui|{
            if ui.button("Klasör değiştir").clicked(){self.folder();}
            if ui.button("Konumu aç").clicked(){
                if let Err(e)=fs::create_dir_all(&self.prefs.root){self.notice=e.to_string()}else{open(&self.prefs.root);}
            }
        });
        ui.label(muted("Mevcut oturumlarını görmek için eski ProTube Sessions klasörünü seç. Dosyalar taşınmaz."));
        ui.separator();
        if ui.checkbox(&mut self.prefs.auto,"Bağlantıyı yapıştırınca otomatik analiz et").changed(){self.save();}
        if choose(ui,"Varsayılan kodlayıcı",&mut self.prefs.device,&["CPU","NVENC","AMF","QSV"]){self.save();}
    });
        panel().show(ui,|ui|{
        ui.set_width(ui.available_width());
        ui.label(text("Medya araçları",18.,INK));
        for file in ["yt-dlp/yt-dlp.exe","node.exe","ffmpeg.exe","ffprobe.exe"]{
            let found=std::env::current_exe().is_ok_and(|p|p.with_file_name("tools").join(file).is_file());
            ui.colored_label(if found{AQUA}else{WARN},format!("{}    ·    {}",file,if found{"Pakette mevcut"}else{"Eksik"}));
        }
        ui.label(muted("Yalnızca indirme iznin olan içerikleri kullan. Korumalı, canlı ve giriş gerektiren yayınlar desteklenmez."));
    });
    }
}
fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
fn choose(ui: &mut Ui, label: &str, value: &mut String, choices: &[&str]) -> bool {
    let mut changed = false;
    ComboBox::from_label(label)
        .selected_text(&*value)
        .show_ui(ui, |ui| {
            for &c in choices {
                changed |= ui.selectable_value(value, c.into(), c).changed();
            }
        });
    changed
}
impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.pump();
        if ctx.input(|i| i.viewport().close_requested())
            && (self.active.is_some() || !self.queue.is_empty())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = true;
        }
        if self.closing && !self.close_confirmed {
            Window::new("ProTube kapatılsın mı?")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("Devam eden ve sırada bekleyen işler iptal edilecek.");
                    ui.horizontal(|ui| {
                        if ui.button("Geri dön").clicked() {
                            self.closing = false;
                        }
                        if ui.button("İptal et ve kapat").clicked() {
                            self.close_confirmed = true;
                            self.queue.clear();
                            if let Some(a) = &self.active {
                                a.stop.store(true, Ordering::Relaxed);
                            } else {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                    });
                });
        }
        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            if let Some(path) = f.path {
                self.import(path);
            }
        }
        backdrop(&ctx.layer_painter(LayerId::background()), ctx.screen_rect());
        SidePanel::left("nav")
            .exact_width(212.)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(Color32::from_black_alpha(53))
                    .inner_margin(Margin::symmetric(20, 25)),
            )
            .show(ctx, |ui| self.sidebar(ui));
        CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin::symmetric(32, 26)))
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .id_salt(self.page as u8)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if !self.notice.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Kapat").clicked() {
                                    self.notice.clear();
                                }
                                ui.colored_label(WARN, &self.notice);
                            });
                        }
                        match self.page {
                            Page::New => self.home(ui),
                            Page::Library => self.library(ui),
                            Page::Queue => self.queue(ui),
                            Page::Settings => self.settings(ui),
                        }
                    });
            });
    }
}
