#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Tweenline: a native keyframe video editor.
mod media;
mod model;
mod render;

use ab_glyph::FontVec;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke};
use model::*;
use render::Bitmap;
use rodio::Source;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const ACCENT: Color32 = Color32::from_rgb(124, 108, 255);
const ROW: f32 = 28.0;

struct Entry {
    dir: PathBuf,
    project: Project,
    thumb: Option<egui::TextureHandle>,
    saved: SystemTime,
}

struct Export {
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Result<(), String>>,
    path: PathBuf,
}

#[derive(Clone, Copy)]
struct Drag {
    id: u64,
    from_x: f32,
    start: f64,
    len: f64,
    resize: bool,
}

struct Editor {
    dir: PathBuf,
    project: Project,
    selected: Option<u64>,
    t: f64,
    playing: Option<(Instant, f64)>,
    sinks: Vec<rodio::Sink>,
    zoom: f32,
    drag: Option<Drag>,
    undo: Vec<String>,
    redo: Vec<String>,
    saved: String,
    saved_at: Instant,
    importing: Option<Receiver<Result<Layer, String>>>,
    export: Option<Export>,
    preview: Option<egui::TextureHandle>,
    preview_key: String,
    frames: HashMap<PathBuf, Arc<Bitmap>>,
}

struct App {
    root: PathBuf,
    entries: Vec<Entry>,
    editor: Option<Editor>,
    new_name: String,
    ratio: usize,
    short_side: u32,
    fps: u32,
    creating: bool,
    delete: Option<PathBuf>,
    message: Option<String>,
    font: Option<FontVec>,
    audio: Option<(rodio::OutputStream, rodio::OutputStreamHandle)>,
}

const RATIOS: [(&str, u32, u32); 6] = [("16:9", 16, 9), ("9:16", 9, 16), ("1:1", 1, 1), ("4:5", 4, 5), ("4:3", 4, 3), ("21:9", 21, 9)];

fn projects_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Tweenline").join("native-projects")
}

fn texture(ctx: &egui::Context, name: &str, b: &Bitmap) -> egui::TextureHandle {
    ctx.load_texture(name, egui::ColorImage::from_rgba_unmultiplied([b.w, b.h], &b.rgba), egui::TextureOptions::LINEAR)
}

fn write_project(dir: &Path, json: &str) -> std::io::Result<()> {
    let temp = dir.join("project.tmp");
    std::fs::write(&temp, json)?;
    std::fs::rename(temp, dir.join("project.json"))
}

fn read_project(dir: &Path) -> Option<Project> {
    serde_json::from_slice(&std::fs::read(dir.join("project.json")).ok()?).ok()
}

fn unique_dir(root: &Path) -> PathBuf {
    let n = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    root.join(format!("p{n}"))
}

fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn preview_bitmap(e: &mut Editor, font: Option<&FontVec>, scale: f64) -> Bitmap {
    let (dir, frames) = (&e.dir, &mut e.frames);
    if frames.len() > 120 {
        frames.clear();
    }
    render::render(&e.project, e.t, scale, font, &mut |l, source_time| {
        let path = if l.kind == Kind::Video { media::preview_frame(dir, l, source_time) } else { dir.join(&l.media) };
        if let Some(b) = frames.get(&path) {
            return Some(b.clone());
        }
        let b = Arc::new(media::load_bitmap(&path)?);
        frames.insert(path, b.clone());
        Some(b)
    })
}

impl Editor {
    fn open(dir: PathBuf, project: Project) -> Editor {
        let json = serde_json::to_string(&project).unwrap_or_default();
        Editor {
            dir,
            project,
            selected: None,
            t: 0.0,
            playing: None,
            sinks: Vec::new(),
            zoom: 80.0,
            drag: None,
            undo: vec![json.clone()],
            redo: Vec::new(),
            saved: json,
            saved_at: Instant::now(),
            importing: None,
            export: None,
            preview: None,
            preview_key: String::new(),
            frames: HashMap::new(),
        }
    }

    fn save(&mut self, font: Option<&FontVec>) -> Result<(), String> {
        let json = serde_json::to_string(&self.project).map_err(|e| e.to_string())?;
        self.saved_at = Instant::now();
        if json == self.saved {
            return Ok(());
        }
        write_project(&self.dir, &json).map_err(|e| format!("Could not save: {e}"))?;
        let thumb = preview_bitmap(self, font, 320.0 / self.project.width.max(self.project.height) as f64);
        let _ = image::save_buffer(self.dir.join("thumb.png"), &thumb.rgba, thumb.w as u32, thumb.h as u32, image::ExtendedColorType::Rgba8);
        self.saved = json;
        Ok(())
    }

    fn stop(&mut self) {
        self.playing = None;
        self.sinks.clear();
    }

    fn play(&mut self, audio: Option<&rodio::OutputStreamHandle>) {
        if self.t >= self.project.duration() - 0.01 {
            self.t = 0.0;
        }
        self.sinks.clear();
        if let Some(handle) = audio {
            for l in self.project.layers.iter().filter(|l| l.has_audio && l.volume > 0.0 && l.start + l.len > self.t) {
                let Ok(file) = std::fs::File::open(media::audio_path(&self.dir, &l.media)) else { continue };
                let Ok(decoder) = rodio::Decoder::new(std::io::BufReader::new(file)) else { continue };
                let Ok(sink) = rodio::Sink::try_new(handle) else { continue };
                let inside = (self.t - l.start).max(0.0);
                let wait = (l.start - self.t).max(0.0);
                sink.append(
                    decoder
                        .skip_duration(Duration::from_secs_f64(l.trim + inside))
                        .take_duration(Duration::from_secs_f64(l.len - inside))
                        .amplify(l.volume as f32)
                        .delay(Duration::from_secs_f64(wait)),
                );
                self.sinks.push(sink);
            }
        }
        self.playing = Some((Instant::now(), self.t));
    }

    fn step_history(&mut self, back: bool) {
        let current = serde_json::to_string(&self.project).unwrap_or_default();
        let target = if back {
            if self.undo.last() == Some(&current) {
                if self.undo.len() < 2 {
                    return;
                }
                if let Some(c) = self.undo.pop() {
                    self.redo.push(c);
                }
            }
            self.undo.last().cloned()
        } else {
            let next = self.redo.pop();
            if let Some(n) = &next {
                self.undo.push(n.clone());
            }
            next
        };
        if let Some(p) = target.and_then(|s| serde_json::from_str::<Project>(&s).ok()) {
            let next_id = self.project.next_id;
            self.project = p;
            self.project.next_id = self.project.next_id.max(next_id);
        }
    }

    fn record_history(&mut self) {
        let json = serde_json::to_string(&self.project).unwrap_or_default();
        if self.undo.last() != Some(&json) {
            self.undo.push(json);
            self.redo.clear();
            if self.undo.len() > 100 {
                self.undo.remove(0);
            }
        }
    }

    fn add(&mut self, kind: Kind) {
        let id = self.project.new_id();
        let name = if kind == Kind::Text { "Title" } else { "Shape" };
        let mut l = Layer::new(id, name, kind, self.t);
        if kind == Kind::Shape {
            l.color = [79, 209, 165];
        }
        self.project.layers.push(l);
        self.selected = Some(id);
    }

    fn delete_selected(&mut self) {
        if let Some(id) = self.selected.take() {
            self.project.layers.retain(|l| l.id != id);
        }
    }

    fn import_dialog(&mut self) {
        let types = ["mp4", "mov", "mkv", "webm", "avi", "m4v", "png", "jpg", "jpeg", "webp", "bmp", "mp3", "wav", "m4a", "aac", "ogg", "flac"];
        let Some(files) = rfd::FileDialog::new().add_filter("Video, image or audio", &types).pick_files() else { return };
        let jobs: Vec<(PathBuf, u64)> = files.into_iter().map(|f| (f, self.project.new_id())).collect();
        let (send, receive) = channel();
        let (dir, start, fps) = (self.dir.clone(), self.t, self.project.fps);
        std::thread::spawn(move || {
            for (file, id) in jobs {
                if send.send(media::import(&file, &dir, id, start, fps)).is_err() {
                    break;
                }
            }
        });
        self.importing = Some(receive);
    }

    fn export_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("MP4 video", &["mp4"]).set_file_name(format!("{}.mp4", self.project.name)).save_file() else { return };
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, done) = channel();
        let (p, dir, out, pr, ca) = (self.project.clone(), self.dir.clone(), path.clone(), progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let _ = send.send(media::export(&p, &dir, &out, &pr, &ca));
        });
        self.export = Some(Export { progress, cancel, done, path });
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> App {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(19, 22, 30);
        visuals.selection.bg_fill = ACCENT;
        cc.egui_ctx.set_visuals(visuals);
        let root = projects_root();
        let _ = std::fs::create_dir_all(&root);
        let mut app = App {
            root,
            entries: Vec::new(),
            editor: None,
            new_name: String::new(),
            ratio: 0,
            short_side: 1080,
            fps: 30,
            creating: false,
            delete: None,
            message: None,
            font: render::load_font(),
            audio: rodio::OutputStream::try_default().ok(),
        };
        app.reload(&cc.egui_ctx);
        if !media::ffmpeg_found() {
            app.message = Some("FFmpeg is not installed, so video and audio cannot be imported or exported.\nIn Command Prompt run:  winget install Gyan.FFmpeg\nthen restart the PC.".into());
        }
        app
    }

    fn reload(&mut self, ctx: &egui::Context) {
        self.entries = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let dir = e.path();
                let project = read_project(&dir)?;
                let saved = dir.join("project.json").metadata().and_then(|m| m.modified()).ok()?;
                let thumb = media::load_bitmap(&dir.join("thumb.png")).map(|b| texture(ctx, "thumb", &b));
                Some(Entry { dir, project, thumb, saved })
            })
            .collect();
        self.entries.sort_by(|a, b| b.saved.cmp(&a.saved));
    }

    fn create(&mut self) {
        let (_, a, b) = RATIOS[self.ratio];
        let even = |n: u32| n / 2 * 2;
        let long = even(self.short_side * a.max(b) / a.min(b));
        let (width, height) = if a >= b { (long, self.short_side) } else { (self.short_side, long) };
        let name = if self.new_name.trim().is_empty() { "Project".to_string() } else { self.new_name.trim().to_string() };
        let project = Project { name, width, height, fps: self.fps, next_id: 0, layers: Vec::new() };
        let dir = unique_dir(&self.root);
        let result = std::fs::create_dir_all(&dir)
            .and_then(|_| write_project(&dir, &serde_json::to_string(&project)?));
        match result {
            Ok(()) => self.editor = Some(Editor::open(dir, project)),
            Err(e) => self.message = Some(format!("Could not create the project: {e}")),
        }
        self.creating = false;
    }

    fn home(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("side").exact_width(220.0).resizable(false).show(ctx, |ui| {
            ui.add_space(16.0);
            ui.colored_label(ACCENT, egui::RichText::new("T W E E N L I N E").monospace().strong());
            ui.add_space(20.0);
            if ui.add_sized([200.0, 36.0], egui::Button::new(egui::RichText::new("+ New project").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                self.new_name = format!("Project {}", self.entries.len() + 1);
                self.creating = true;
            }
        });
        let mut reload = false;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(10.0);
            ui.heading("Your projects");
            ui.add_space(10.0);
            if self.entries.is_empty() {
                ui.label("No projects yet. Press New project to start one.");
            }
            let mut open = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, entry) in self.entries.iter_mut().enumerate() {
                        ui.group(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(240.0);
                                let (rect, response) = ui.allocate_exact_size(vec2(240.0, 135.0), Sense::click());
                                ui.painter().rect_filled(rect, 6.0, Color32::BLACK);
                                if let Some(t) = &entry.thumb {
                                    let size = t.size_vec2();
                                    let fit = size * (rect.width() / size.x).min(rect.height() / size.y);
                                    ui.painter().image(t.id(), Rect::from_center_size(rect.center(), fit), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                                }
                                if response.clicked() {
                                    open = Some(i);
                                }
                                ui.strong(&entry.project.name);
                                ui.weak(format!("{} x {}  |  {} FPS", entry.project.width, entry.project.height, entry.project.fps));
                                ui.horizontal(|ui| {
                                    if ui.button("Open").clicked() {
                                        open = Some(i);
                                    }
                                    if ui.button("Duplicate").clicked() {
                                        let to = unique_dir(&self.root);
                                        let mut copy = entry.project.clone();
                                        copy.name += " copy";
                                        let result = copy_folder(&entry.dir, &to).and_then(|_| write_project(&to, &serde_json::to_string(&copy)?));
                                        if let Err(e) = result {
                                            self.message = Some(format!("Could not duplicate: {e}"));
                                        }
                                        reload = true;
                                    }
                                    if ui.button("Delete").clicked() {
                                        self.delete = Some(entry.dir.clone());
                                    }
                                });
                            });
                        });
                    }
                });
            });
            if let Some(entry) = open.and_then(|i| self.entries.get(i)) {
                self.editor = Some(Editor::open(entry.dir.clone(), entry.project.clone()));
            }
        });
        if self.creating {
            egui::Window::new("New project").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut self.new_name);
                ui.label("Aspect ratio");
                ui.horizontal(|ui| {
                    for (i, (name, _, _)) in RATIOS.iter().enumerate() {
                        ui.selectable_value(&mut self.ratio, i, *name);
                    }
                });
                ui.label("Resolution");
                ui.horizontal(|ui| {
                    for (side, name) in [(720, "720p"), (1080, "1080p"), (2160, "4K")] {
                        ui.selectable_value(&mut self.short_side, side, name);
                    }
                });
                ui.label("Frame rate");
                ui.horizontal(|ui| {
                    for fps in [24, 30, 60] {
                        ui.selectable_value(&mut self.fps, fps, format!("{fps} FPS"));
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.creating = false;
                    }
                    if ui.button("Create project").clicked() {
                        self.create();
                    }
                });
            });
        }
        if let Some(dir) = self.delete.clone() {
            egui::Window::new("Delete project?").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("The project and its saved media will be removed. This cannot be undone.");
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.delete = None;
                    }
                    if ui.button("Delete").clicked() {
                        if let Err(e) = std::fs::remove_dir_all(&dir) {
                            self.message = Some(format!("Could not delete: {e}"));
                        }
                        self.delete = None;
                        reload = true;
                    }
                });
            });
        }
        if reload {
            self.reload(ctx);
        }
    }

    /// Returns false when the user goes back to Home.
    fn edit(&mut self, ctx: &egui::Context, e: &mut Editor) -> bool {
        let font = self.font.as_ref();
        let handle = self.audio.as_ref().map(|a| &a.1);
        let mut stay = true;

        if let Some(receive) = &e.importing {
            loop {
                match receive.try_recv() {
                    Ok(Ok(layer)) => {
                        e.selected = Some(layer.id);
                        e.project.layers.push(layer);
                    }
                    Ok(Err(message)) => self.message = Some(message),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        e.importing = None;
                        break;
                    }
                }
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some((started, from)) = e.playing {
            e.t = from + started.elapsed().as_secs_f64();
            if e.t >= e.project.duration() {
                e.t = e.project.duration();
                e.stop();
            }
            ctx.request_repaint();
        }

        let busy = e.importing.is_some() || e.export.is_some();
        if !busy && !ctx.wants_keyboard_input() {
            let (space, delete, left, right, undo, redo) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::Delete),
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                    i.modifiers.command && i.key_pressed(egui::Key::Z),
                    i.modifiers.command && i.key_pressed(egui::Key::Y),
                )
            });
            if space {
                if e.playing.is_some() { e.stop() } else { e.play(handle) }
            }
            if delete {
                e.delete_selected();
            }
            let frame = 1.0 / e.project.fps as f64;
            if left || right {
                e.stop();
                e.t = (e.t + if left { -frame } else { frame }).max(0.0);
            }
            if undo || redo {
                e.stop();
                e.step_history(undo);
            }
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if ui.button("Home").clicked() {
                        e.stop();
                        match e.save(font) {
                            Ok(()) => stay = false,
                            Err(m) => self.message = Some(m),
                        }
                    }
                    ui.add(egui::TextEdit::singleline(&mut e.project.name).desired_width(160.0));
                    ui.separator();
                    if ui.button("+ Media").clicked() {
                        e.stop();
                        e.import_dialog();
                    }
                    if ui.button("+ Text").clicked() {
                        e.add(Kind::Text);
                    }
                    if ui.button("+ Shape").clicked() {
                        e.add(Kind::Shape);
                    }
                    if ui.button("Split").clicked() {
                        if let Some(id) = e.selected {
                            e.selected = e.project.split(id, e.t).or(e.selected);
                        }
                    }
                    if ui.button("Delete").clicked() {
                        e.delete_selected();
                    }
                    ui.separator();
                    if ui.button("Undo").clicked() {
                        e.step_history(true);
                    }
                    if ui.button("Redo").clicked() {
                        e.step_history(false);
                    }
                    if ui.add(egui::Button::new(egui::RichText::new("Export MP4").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                        e.stop();
                        e.export_dialog();
                    }
                });
                if e.importing.is_some() {
                    ui.spinner();
                    ui.label("Importing… long videos take a while");
                }
            });
            ui.add_space(4.0);
        });
        egui::SidePanel::right("props").default_width(290.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| properties(ui, e));
        });
        egui::TopBottomPanel::bottom("timeline").resizable(true).default_height(250.0).min_height(120.0).show(ctx, |ui| {
            timeline(ui, e, handle);
        });
        egui::CentralPanel::default().show(ctx, |ui| preview(ui, e, font));

        if let Some(x) = &e.export {
            let result = x.done.try_recv();
            egui::Window::new("Exporting").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.add(egui::ProgressBar::new(x.progress.load(Ordering::Relaxed) as f32 / 1000.0).show_percentage());
                if ui.button("Cancel").clicked() {
                    x.cancel.store(true, Ordering::Relaxed);
                }
            });
            match result {
                Ok(done) => {
                    self.message = Some(match done {
                        Ok(()) => format!("Saved {}", x.path.display()),
                        Err(m) => m,
                    });
                    e.export = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.message = Some("Export stopped unexpectedly.".into());
                    e.export = None;
                }
            }
        }

        // one undo step per finished action, not per mouse movement
        if !ctx.input(|i| i.pointer.any_down()) && !ctx.wants_keyboard_input() {
            e.record_history();
        }
        if e.saved_at.elapsed() > Duration::from_secs(3) {
            if let Err(m) = e.save(font) {
                self.message = Some(m);
            }
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        stay
    }
}

fn properties(ui: &mut egui::Ui, e: &mut Editor) {
    let t = e.t;
    let Some(l) = e.project.layers.iter_mut().find(|l| Some(l.id) == e.selected) else {
        ui.label("Add media, text or a shape, then select it.");
        return;
    };
    let number = |ui: &mut egui::Ui, label: &str, v: &mut f64, speed: f64, range: std::ops::RangeInclusive<f64>| {
        ui.horizontal(|ui| {
            ui.label(label);
            ui.add(egui::DragValue::new(v).speed(speed).range(range));
        });
    };
    ui.text_edit_singleline(&mut l.name);
    number(ui, "Start (s)", &mut l.start, 0.05, 0.0..=36000.0);
    let timed = matches!(l.kind, Kind::Video | Kind::Audio);
    let longest = if timed { (l.source_len - l.trim).max(0.1) } else { 36000.0 };
    number(ui, "Length (s)", &mut l.len, 0.05, 0.1..=longest);
    if timed {
        let most = (l.source_len - 0.1).max(0.0);
        number(ui, "Trim in (s)", &mut l.trim, 0.05, 0.0..=most);
        l.len = l.len.min((l.source_len - l.trim).max(0.1));
    }
    if l.has_audio {
        number(ui, "Volume", &mut l.volume, 0.01, 0.0..=2.0);
    }
    if l.kind == Kind::Text {
        ui.text_edit_multiline(&mut l.text);
        ui.add(egui::Slider::new(&mut l.font_size, 10.0..=400.0).text("Size"));
    }
    if matches!(l.kind, Kind::Text | Kind::Shape) {
        ui.horizontal(|ui| {
            ui.label("Colour");
            ui.color_edit_button_srgb(&mut l.color);
        });
    }
    if l.kind == Kind::Shape {
        ui.checkbox(&mut l.ellipse, "Ellipse");
    }
    if l.kind == Kind::Audio {
        return;
    }
    ui.separator();
    let inside = l.active(t);
    let local = t - l.start;
    for (i, name) in PROP_NAMES.iter().enumerate() {
        let prop = &mut l.props[i];
        ui.horizontal(|ui| {
            ui.label(*name);
            let mut v = prop.value(local);
            let editable = inside || prop.keys.is_empty();
            if ui.add_enabled(editable, egui::DragValue::new(&mut v).speed(1.0)).changed() {
                prop.set(local, v);
            }
            let keyed = prop.key_at(local).is_some();
            if ui.add_enabled(inside, egui::Button::new("Key").selected(keyed)).on_hover_text("Add or remove a keyframe here").clicked() {
                prop.toggle(local);
            }
            if let Some(k) = prop.key_at(local) {
                let ease = &mut prop.keys[k].ease;
                egui::ComboBox::from_id_salt(i).selected_text(ease.name()).show_ui(ui, |ui| {
                    for option in Ease::ALL {
                        ui.selectable_value(ease, option, option.name());
                    }
                });
            }
        });
    }
}

fn preview(ui: &mut egui::Ui, e: &mut Editor, font: Option<&FontVec>) {
    let (w, h) = (e.project.width as f32, e.project.height as f32);
    let space = ui.available_size();
    let fit = (space.x / w).min(space.y / h).max(0.01);
    let (area, response) = ui.allocate_exact_size(space, Sense::drag());
    let rect = Rect::from_center_size(area.center(), vec2(w * fit, h * fit));
    // render no larger than 960 pixels across to stay responsive
    let scale = (960.0 / w.max(h) as f64).min((fit * ui.ctx().pixels_per_point()) as f64);
    let key = format!("{}|{:.3}|{:.3}", serde_json::to_string(&e.project).unwrap_or_default(), e.t, scale);
    if key != e.preview_key || e.preview.is_none() {
        let b = preview_bitmap(e, font, scale);
        e.preview = Some(texture(ui.ctx(), "preview", &b));
        e.preview_key = key;
    }
    if let Some(t) = &e.preview {
        ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    if response.dragged() {
        let delta = response.drag_delta() / fit;
        let time = e.t;
        if let Some(l) = e.project.layers.iter_mut().find(|l| Some(l.id) == e.selected && l.kind != Kind::Audio && l.active(time)) {
            let local = time - l.start;
            for (prop, d) in [(X, delta.x), (Y, delta.y)] {
                let v = l.props[prop].value(local) + d as f64;
                l.props[prop].set(local, v);
            }
        }
    }
}

fn layer_colour(kind: Kind) -> Color32 {
    match kind {
        Kind::Video => Color32::from_rgb(52, 92, 170),
        Kind::Image => Color32::from_rgb(40, 130, 100),
        Kind::Audio => Color32::from_rgb(160, 110, 40),
        Kind::Text => Color32::from_rgb(150, 70, 115),
        Kind::Shape => Color32::from_rgb(100, 80, 170),
    }
}

fn timeline(ui: &mut egui::Ui, e: &mut Editor, audio: Option<&rodio::OutputStreamHandle>) {
    ui.horizontal(|ui| {
        if ui.button("|<").on_hover_text("Go to start").clicked() {
            e.stop();
            e.t = 0.0;
        }
        if ui.add_sized([70.0, 22.0], egui::Button::new(if e.playing.is_some() { "Pause" } else { "Play" })).clicked() {
            if e.playing.is_some() { e.stop() } else { e.play(audio) }
        }
        ui.monospace(format!("{:.2} s", e.t));
        ui.add(egui::Slider::new(&mut e.zoom, 10.0..=300.0).logarithmic(true).show_value(false).text("Zoom"));
    });
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            let count = e.project.layers.len();
            let height = ROW * (count as f32 + 1.0);
            // names, top layer first
            let (names, clicked) = ui.allocate_exact_size(vec2(150.0, height), Sense::click());
            for (row, l) in e.project.layers.iter().rev().enumerate() {
                let y = names.top() + ROW * (row as f32 + 1.0);
                if Some(l.id) == e.selected {
                    ui.painter().rect_filled(Rect::from_min_size(pos2(names.left(), y), vec2(150.0, ROW)), 4.0, Color32::from_rgb(40, 45, 62));
                }
                ui.painter().with_clip_rect(names).text(pos2(names.left() + 6.0, y + ROW / 2.0), Align2::LEFT_CENTER, &l.name, FontId::proportional(13.0), Color32::LIGHT_GRAY);
                if clicked.clicked() && clicked.interact_pointer_pos().is_some_and(|p| p.y >= y && p.y < y + ROW) {
                    e.selected = Some(l.id);
                }
            }
            egui::ScrollArea::horizontal().show(ui, |ui| tracks(ui, e, height));
        });
    });
}

fn tracks(ui: &mut egui::Ui, e: &mut Editor, height: f32) {
    let zoom = e.zoom;
    let seconds = (e.project.duration() + 5.0).max(20.0);
    let width = (seconds as f32 * zoom).max(ui.available_width());
    let (area, response) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    let x_of = |t: f64| area.left() + t as f32 * zoom;
    let step = if zoom < 25.0 { 10 } else if zoom < 60.0 { 5 } else { 1 };
    for s in (0..seconds as u64).step_by(step) {
        let x = x_of(s as f64);
        painter.line_segment([pos2(x, area.top()), pos2(x, area.bottom())], Stroke::new(1.0, Color32::from_gray(45)));
        painter.text(pos2(x + 3.0, area.top() + ROW / 2.0), Align2::LEFT_CENTER, format!("{s}s"), FontId::proportional(11.0), Color32::GRAY);
    }
    let clip_rect = |row: usize, l: &Layer| {
        let y = area.top() + ROW * (row as f32 + 1.0);
        Rect::from_min_max(pos2(x_of(l.start), y + 3.0), pos2(x_of(l.start + l.len), y + ROW - 3.0))
    };
    for (row, l) in e.project.layers.iter().rev().enumerate() {
        let rect = clip_rect(row, l);
        painter.rect_filled(rect, 5.0, layer_colour(l.kind));
        if Some(l.id) == e.selected {
            let corners = vec![rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
            painter.add(Shape::closed_line(corners, Stroke::new(1.5, Color32::WHITE)));
        }
        painter.with_clip_rect(rect.intersect(area)).text(rect.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, &l.name, FontId::proportional(12.0), Color32::WHITE);
        for key in l.props.iter().flat_map(|p| p.keys.iter()) {
            let c: Pos2 = pos2(x_of(l.start + key.t), rect.bottom() - 5.0);
            painter.add(Shape::convex_polygon(vec![c + vec2(0.0, -4.0), c + vec2(4.0, 0.0), c + vec2(0.0, 4.0), c + vec2(-4.0, 0.0)], Color32::from_rgb(255, 200, 87), Stroke::NONE));
        }
    }
    let head = x_of(e.t);
    painter.line_segment([pos2(head, area.top()), pos2(head, area.bottom())], Stroke::new(2.0, Color32::WHITE));

    let origin = ui.input(|i| i.pointer.press_origin());
    if response.drag_started() || response.clicked() {
        let at = origin.or_else(|| response.interact_pointer_pos());
        e.drag = None;
        if let Some(at) = at {
            let hit = e.project.layers.iter().rev().enumerate().find(|(row, l)| clip_rect(*row, l).contains(at));
            if let Some((row, l)) = hit {
                e.selected = Some(l.id);
                let resize = clip_rect(row, l).right() - at.x < 8.0;
                if response.drag_started() {
                    e.drag = Some(Drag { id: l.id, from_x: at.x, start: l.start, len: l.len, resize });
                }
            }
        }
    }
    if let Some(p) = response.interact_pointer_pos() {
        if let Some(d) = e.drag {
            if let Some(l) = e.project.layers.iter_mut().find(|l| l.id == d.id) {
                let moved = ((p.x - d.from_x) / zoom) as f64;
                if d.resize {
                    let longest = if matches!(l.kind, Kind::Video | Kind::Audio) { (l.source_len - l.trim).max(0.1) } else { 36000.0 };
                    l.len = (d.len + moved).clamp(0.1, longest);
                } else {
                    l.start = (d.start + moved).max(0.0);
                }
            }
        } else if response.clicked() || response.dragged() {
            // clicking the ruler or empty space moves the playhead
            let on_clip = response.clicked() && e.project.layers.iter().rev().enumerate().any(|(row, l)| clip_rect(row, l).contains(p));
            if !on_clip {
                e.stop();
                e.t = ((p.x - area.left()) / zoom).max(0.0) as f64;
            }
        }
    }
    if response.drag_stopped() {
        e.drag = None;
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        match self.editor.take() {
            Some(mut editor) => {
                if self.edit(ctx, &mut editor) {
                    self.editor = Some(editor);
                } else {
                    self.reload(ctx);
                }
            }
            None => self.home(ctx),
        }
        if let Some(message) = self.message.clone() {
            egui::Window::new("Tweenline").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(message);
                if ui.button("OK").clicked() {
                    self.message = None;
                }
            });
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(e) = &mut self.editor {
            let _ = e.save(self.font.as_ref());
        }
    }
}

fn main() {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1366.0, 820.0]).with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("Tweenline", options, Box::new(|cc| Ok(Box::new(App::new(cc))))) {
        rfd::MessageDialog::new().set_title("Tweenline could not start").set_description(e.to_string()).show();
    }
}
