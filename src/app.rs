use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, FontId, Key, KeyboardShortcut, Layout, Modifiers,
    Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2,
};

use crate::media::{self, Export, Player, Quality, Request, Stage};
use crate::rallies::Rallies;
use crate::rallylog;
use crate::reel::{Reel, compare_names, file_name};
use crate::sessions::{Sessions, format_time};

const SPEEDS: [f64; 5] = [1.0, 2.0, 4.0, 8.0, 16.0];
const THUMBS: usize = 48;
const VIDEO_EXTENSIONS: [&str; 8] = ["mp4", "mov", "mkv", "avi", "m4v", "mts", "m2ts", "webm"];
const SESSION: Color32 = Color32::from_rgb(76, 194, 128);
const OPEN_SESSION: Color32 = Color32::from_rgb(240, 180, 60);
const BOUNDARY: Color32 = Color32::from_rgb(90, 160, 255);
const PLAYHEAD: Color32 = Color32::from_rgb(255, 80, 80);
const FULL: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

const HELP: &str = "Space: play or pause    Left/Right: 5 s, with Shift 1 s, with Ctrl 1 min    \
                    Up/Down: speed    S: start    E: end    X: split    Ctrl+Z: undo";

pub struct App {
    project: Option<Project>,
    /// Videos whose length is being read.
    opening: Option<Receiver<Result<Opened, String>>>,
    dialog: Option<Receiver<Picked>>,
    /// Rallies that wait for their recordings to be opened.
    rallies: Option<Rallies>,
    upload: Upload,
    message: Option<Message>,
}

/// Whether and where the small files are sent. This is kept between runs.
#[derive(Clone, Default)]
struct Upload {
    on: bool,
    address: String,
}

impl Upload {
    const ON: &str = "send to rallylog";
    const ADDRESS: &str = "rallylog address";

    fn load(storage: &dyn eframe::Storage) -> Self {
        Self {
            on: storage.get_string(Self::ON).is_some_and(|on| on == "yes"),
            address: storage.get_string(Self::ADDRESS).unwrap_or_default(),
        }
    }

    fn save(&self, storage: &mut dyn eframe::Storage) {
        let on = if self.on { "yes" } else { "no" };
        storage.set_string(Self::ON, on.to_owned());
        storage.set_string(Self::ADDRESS, self.address.trim().to_owned());
    }

    fn has_address(&self) -> bool {
        !self.address.trim().is_empty()
    }
}

struct Opened {
    reel: Reel,
    how: Open,
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    /// Close what is open and start over.
    Replace,
    /// Put the videos after the ones that are open.
    Add,
}

enum Picked {
    Files(Vec<PathBuf>, Open),
    Folder(PathBuf),
    Nothing,
}

struct Message {
    text: String,
    error: bool,
    /// Where to go next.
    link: Option<String>,
}

/// The opened videos and what the user has marked in them.
struct Project {
    reel: Reel,
    duration: f64,
    player: Player,
    frame: Option<TextureHandle>,
    thumbs: Vec<Option<TextureHandle>>,
    incoming_thumbs: Receiver<(usize, Vec<u8>)>,
    position: f64,
    playing: bool,
    speed: usize,
    sessions: Sessions,
    folder: PathBuf,
    quality: Quality,
    export: Option<Export>,
    /// Small files that rallylog did not receive.
    unsent: Vec<PathBuf>,
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        files: Vec<PathBuf>,
        storage: Option<&dyn eframe::Storage>,
    ) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        let mut app = Self {
            project: None,
            opening: None,
            dialog: None,
            rallies: None,
            upload: storage.map(Upload::load).unwrap_or_default(),
            message: None,
        };
        if !files.is_empty() {
            app.open(ctx, files, Open::Replace);
        }
        app
    }

    /// Opens videos, rally files, or both together.
    fn open(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, how: Open) {
        if self.exporting() || self.opening.is_some() {
            self.message = Some(error("Wait until the current work is finished"));
            return;
        }
        self.message = None;
        let is_rally_file = |path: &PathBuf| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        };
        let (rally_files, mut paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(is_rally_file);
        if let Some(path) = rally_files.first() {
            match Rallies::read(path) {
                Ok(rallies) => self.rallies = Some(rallies),
                Err(e) => self.message = Some(error(format!("{e:#}"))),
            }
        }
        if paths.is_empty() {
            self.place_rallies();
            return;
        }
        paths.sort_by(|a, b| compare_names(&file_name(a), &file_name(b)));
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let sources: anyhow::Result<Vec<_>> = paths.into_iter().map(media::open).collect();
            let opened = sources.map(|sources| Opened {
                reel: Reel { sources },
                how,
            });
            let _ = sender.send(opened.map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        self.opening = Some(receiver);
    }

    /// Puts waiting rallies on the timeline once their recordings are open.
    fn place_rallies(&mut self) {
        let Some(rallies) = self.rallies.take() else {
            return;
        };
        let none = Reel::default();
        let reel = self.project.as_ref().map_or(&none, |p| &p.reel);
        let placed = rallies.missing(reel).and_then(|missing| {
            if missing.is_empty() {
                rallies.place(reel).map(Ok)
            } else {
                Ok(Err(missing.join(", ")))
            }
        });
        self.message = Some(match placed {
            Ok(Ok(placed)) => {
                let count = placed.len();
                if let Some(project) = &mut self.project {
                    project.show_rallies(&rallies.title, placed);
                }
                Message {
                    text: format!("Loaded {count} rallies of {}", rallies.title),
                    error: false,
                    link: None,
                }
            }
            Ok(Err(missing)) => {
                self.rallies = Some(rallies);
                Message {
                    text: format!("Now add {missing} to place the rallies"),
                    error: false,
                    link: None,
                }
            }
            Err(e) => error(format!("{e:#}")),
        });
    }

    fn opened(&mut self, ctx: &egui::Context, opened: Opened) {
        match &mut self.project {
            Some(project) if opened.how == Open::Add => {
                let mut reel = project.reel.clone();
                reel.sources.extend(opened.reel.sources);
                project.set_reel(ctx, reel);
            }
            _ => self.project = Some(Project::new(ctx, opened.reel)),
        }
        self.place_rallies();
    }

    /// Shows a system dialog on another thread, so the window keeps responding.
    fn pick(&mut self, ctx: &egui::Context, show: impl FnOnce() -> Picked + Send + 'static) {
        if self.dialog.is_some() {
            return;
        }
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(show());
            ctx.request_repaint();
        });
        self.dialog = Some(receiver);
    }

    fn pick_videos(&mut self, ctx: &egui::Context, how: Open) {
        self.pick(ctx, move || {
            rfd::FileDialog::new()
                .add_filter("Videos", &VIDEO_EXTENSIONS)
                .add_filter("All files", &["*"])
                .pick_files()
                .map_or(Picked::Nothing, |paths| Picked::Files(paths, how))
        });
    }

    fn pick_rallies(&mut self, ctx: &egui::Context) {
        self.pick(ctx, || {
            rfd::FileDialog::new()
                .add_filter("Rallies from rallylog", &["json"])
                .pick_file()
                .map_or(Picked::Nothing, |path| Picked::Files(vec![path], Open::Add))
        });
    }

    fn exporting(&self) -> bool {
        self.project.as_ref().is_some_and(|v| v.export.is_some())
    }

    fn receive(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.opening.as_ref().and_then(|r| r.try_recv().ok()) {
            self.opening = None;
            match result {
                Ok(opened) => self.opened(ctx, opened),
                Err(text) => self.message = Some(error(text)),
            }
        }
        if let Some(picked) = self.dialog.as_ref().and_then(|r| r.try_recv().ok()) {
            self.dialog = None;
            match picked {
                Picked::Files(paths, how) => self.open(ctx, paths, how),
                Picked::Folder(folder) => {
                    if let Some(project) = &mut self.project {
                        project.folder = folder;
                    }
                }
                Picked::Nothing => {}
            }
        }
        let dropped: Vec<_> = ctx.input(|i| {
            let files = i.raw.dropped_files.iter();
            files.map(|f| f.path().to_owned()).collect()
        });
        if !dropped.is_empty() {
            self.open(ctx, dropped, Open::Add);
        }
        if let Some(project) = &mut self.project {
            project.receive(ctx);
            if let Some(message) = project.finish_export(&self.upload) {
                self.message = Some(message);
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let open = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
        if ctx.input_mut(|i| i.consume_shortcut(&open)) {
            self.pick_videos(ctx, Open::Replace);
        }
        if ctx.text_edit_focused() {
            return;
        }
        if let Some(project) = &mut self.project
            && let Some(result) = project.shortcuts(ctx)
        {
            self.message = result.err().map(error);
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open videos…").clicked() {
                self.pick_videos(ui.ctx(), Open::Replace);
            }
            if self.project.is_some() && ui.button("Add videos…").clicked() {
                self.pick_videos(ui.ctx(), Open::Add);
            }
            if ui
                .button("Load rallies…")
                .on_hover_text("Cut the rallies you confirmed in rallylog out of the recordings")
                .clicked()
            {
                self.pick_rallies(ui.ctx());
            }
            if let Some(project) = &self.project {
                let (index, _) = project.reel.at(project.position);
                ui.strong(project.reel.sources[index].name());
                let count = project.reel.sources.len();
                if count > 1 {
                    ui.weak(format!("{} of {count}", index + 1));
                }
            }
            if self.opening.is_some() {
                ui.spinner();
            }
            if let Some(message) = &self.message {
                let color = if message.error { PLAYHEAD } else { SESSION };
                ui.colored_label(color, &message.text);
                if let Some(link) = &message.link {
                    ui.hyperlink_to("Open rallylog", link);
                }
            }
        });
    }

    fn side_panel(&mut self, ui: &mut Ui) {
        let Some(project) = &mut self.project else {
            return;
        };
        ui.add_space(6.0);
        if project.reel.sources.len() > 1 {
            project.video_list(ui);
            ui.separator();
        }
        ui.horizontal(|ui| {
            ui.heading("Sessions");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_join = project.sessions.list().len() > 1 && project.export.is_none();
                if ui
                    .add_enabled(can_join, egui::Button::new("Join all").small())
                    .on_hover_text("Make one file from all sessions, without what is between them")
                    .clicked()
                {
                    project.sessions.join_all();
                }
            });
        });
        let footer = 235.0;
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - footer)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(result) = project.session_list(ui) {
                    self.message = result.err().map(error);
                }
            });
        ui.separator();
        let change = ui
            .horizontal(|ui| {
                ui.label("Save to");
                if ui.button("Show").clicked() {
                    let folder = project.output_folder();
                    show_folder(if folder.is_dir() {
                        &folder
                    } else {
                        &project.folder
                    });
                }
                ui.add_enabled(project.export.is_none(), egui::Button::new("Change…"))
                    .clicked()
            })
            .inner;
        if change {
            let start = project.folder.clone();
            self.pick(ui.ctx(), move || {
                rfd::FileDialog::new()
                    .set_directory(start)
                    .pick_folder()
                    .map_or(Picked::Nothing, Picked::Folder)
            });
        }
        let Some(project) = &mut self.project else {
            return;
        };
        ui.add(egui::Label::new(project.output_folder().to_string_lossy()).truncate());
        ui.add_space(4.0);
        ui.add_enabled_ui(project.export.is_none(), |ui| {
            ui.checkbox(&mut project.quality.small, "Small files for rallylog");
            ui.add_enabled_ui(project.quality.small, |ui| {
                ui.checkbox(&mut self.upload.on, "Send them to rallylog to be analysed")
                    .on_hover_text("rallylog finds the rallies and makes the summaries by itself");
                if self.upload.on {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.upload.address)
                            .hint_text("Address of your rallylog")
                            .desired_width(f32::INFINITY),
                    );
                }
            });
            ui.checkbox(&mut project.quality.full, "Full-quality files")
                .on_hover_text("Copied without re-encoding. They can start up to a second early.");
        });
        if let Some(export) = &project.export {
            let state = export.state();
            let what = match state.stage {
                Stage::Full => "Full quality",
                Stage::Small => "Session",
                Stage::Send => "Sending",
            };
            let current = (state.done as usize + 1).min(export.total);
            let text = format!("{what} {current} of {}", export.total);
            let done = state.done / export.total as f64;
            ui.add(egui::ProgressBar::new(done as f32).text(text));
            if ui.button("Cancel").clicked() {
                export.cancel();
            }
        } else {
            let unsent = project.unsent.len();
            if unsent > 0 {
                let again = egui::Button::new(format!("Send {} again", sessions(unsent)));
                if ui.add_enabled(self.upload.has_address(), again).clicked() {
                    self.message = None;
                    project.send_again(ui.ctx(), self.upload.address.clone());
                }
            }
            let count = project.sessions.list().len();
            let send = self.upload.on && project.quality.small;
            let label = match send {
                true => format!("Export and analyse {}", sessions(count)),
                false => format!("Export {}", sessions(count)),
            };
            let button = egui::Button::new(RichText::new(label).size(16.0))
                .min_size(vec2(ui.available_width(), 36.0));
            let any = project.quality.small || project.quality.full;
            let ready = count > 0 && any && (!send || self.upload.has_address());
            if ui.add_enabled(ready, button).clicked() {
                let send_to = send.then(|| self.upload.address.clone());
                let started = project.start_export(ui.ctx(), send_to);
                self.message = started.err().map(|e| error(e.to_string()));
            }
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.upload.save(storage);
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.shortcuts(&ctx);

        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        if self.project.is_some() {
            egui::Panel::right("sessions")
                .resizable(false)
                .exact_size(300.0)
                .show(ui, |ui| self.side_panel(ui));
            egui::Panel::bottom("timeline").show(ui, |ui| {
                if let Some(project) = &mut self.project
                    && let Some(result) = project.controls(ui)
                {
                    self.message = result.err().map(error);
                }
            });
        }
        egui::CentralPanel::default().show(ui, |ui| match &mut self.project {
            Some(project) => project.preview(ui),
            None => {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("Drop one or more videos here, or press Ctrl+O").size(20.0),
                    );
                });
            }
        });
    }
}

/// The result of an edit, or `None` when nothing was edited.
type Edit = Option<Result<(), &'static str>>;

impl Project {
    fn new(ctx: &egui::Context, reel: Reel) -> Self {
        let folder = reel.sources[0].path.parent().unwrap_or(Path::new(""));
        let (player, incoming_thumbs) = start_decoding(ctx, &reel);
        let mut project = Self {
            folder: folder.to_owned(),
            duration: reel.duration(),
            reel,
            player,
            frame: None,
            thumbs: vec![None; THUMBS],
            incoming_thumbs,
            position: 0.0,
            playing: false,
            speed: 0,
            sessions: Sessions::default(),
            quality: Quality {
                small: true,
                full: false,
            },
            export: None,
            unsent: Vec::new(),
        };
        project.show_position();
        project
    }

    /// Changes the videos but keeps the marks, which stay at the same times.
    fn set_reel(&mut self, ctx: &egui::Context, reel: Reel) {
        (self.player, self.incoming_thumbs) = start_decoding(ctx, &reel);
        self.thumbs = vec![None; THUMBS];
        self.duration = reel.duration();
        self.reel = reel;
        self.seek(self.position);
    }

    /// Replaces the marks with rallies, to be cut in full quality.
    fn show_rallies(&mut self, title: &str, rallies: Vec<Vec<(f64, f64)>>) {
        let first = rallies[0][0].0;
        let named = rallies.into_iter().enumerate();
        self.sessions.replace(
            named
                .map(|(i, parts)| (format!("{title} rally {:02}", i + 1), parts))
                .collect(),
        );
        self.quality = Quality {
            small: false,
            full: true,
        };
        self.seek(first);
    }

    /// Small files have their own folder. Full-quality files go next to it.
    fn output_folder(&self) -> PathBuf {
        if self.quality.small {
            self.folder.join(media::SMALL_FOLDER)
        } else {
            self.folder.clone()
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        if let Some(frame) = self.player.take_frame() {
            if self.playing && self.player.is_current(&frame) {
                self.position = frame.time;
            }
            let (w, h) = media::PREVIEW;
            let image = ColorImage::from_rgba_premultiplied([w, h], &frame.rgba);
            match &mut self.frame {
                Some(texture) => texture.set(image, TextureOptions::LINEAR),
                None => {
                    self.frame = Some(ctx.load_texture("frame", image, TextureOptions::LINEAR));
                }
            }
        }
        if self.playing && self.player.ended() {
            self.playing = false;
        }
        for (i, rgba) in self.incoming_thumbs.try_iter() {
            let (w, h) = media::THUMB;
            let image = ColorImage::from_rgba_premultiplied([w, h], &rgba);
            self.thumbs[i] = Some(ctx.load_texture("thumb", image, TextureOptions::LINEAR));
        }
    }

    fn seek(&mut self, t: f64) {
        self.position = t.clamp(0.0, self.duration);
        self.show_position();
    }

    fn show_position(&mut self) {
        if self.playing {
            self.player.play(self.position, SPEEDS[self.speed]);
        } else {
            self.player.still(self.position);
        }
    }

    fn toggle_play(&mut self) {
        self.playing = !self.playing;
        if self.playing && self.position >= self.duration - 0.2 {
            self.position = 0.0;
        }
        self.show_position();
    }

    fn set_speed(&mut self, speed: usize) {
        self.speed = speed;
        if self.playing {
            self.show_position();
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) -> Edit {
        let pressed = |modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        // Modified keys first: a plain shortcut also matches with Shift held.
        for (modifiers, step) in [
            (Modifiers::COMMAND, 60.0),
            (Modifiers::SHIFT, 1.0),
            (Modifiers::NONE, 5.0),
        ] {
            if pressed(modifiers, Key::ArrowLeft) {
                self.seek(self.position - step);
            }
            if pressed(modifiers, Key::ArrowRight) {
                self.seek(self.position + step);
            }
        }
        if pressed(Modifiers::NONE, Key::Home) {
            self.seek(0.0);
        }
        if pressed(Modifiers::NONE, Key::End) {
            self.seek(self.duration);
        }
        if pressed(Modifiers::NONE, Key::Space) {
            self.toggle_play();
        }
        if pressed(Modifiers::NONE, Key::ArrowUp) && self.speed + 1 < SPEEDS.len() {
            self.set_speed(self.speed + 1);
        }
        if pressed(Modifiers::NONE, Key::ArrowDown) && self.speed > 0 {
            self.set_speed(self.speed - 1);
        }
        if pressed(Modifiers::COMMAND, Key::Z) {
            self.sessions.undo();
            return Some(Ok(()));
        }
        if pressed(Modifiers::NONE, Key::S) {
            self.sessions.start(self.position);
            return Some(Ok(()));
        }
        if pressed(Modifiers::NONE, Key::E) {
            return Some(self.sessions.end(self.position));
        }
        if pressed(Modifiers::NONE, Key::X) {
            return Some(self.sessions.split(self.position));
        }
        None
    }

    fn preview(&mut self, ui: &mut Ui) {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
        if let Some(frame) = &self.frame {
            let size = frame.resolution_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            let image = Rect::from_center_size(rect.center(), size * scale);
            ui.painter().image(frame.id(), image, FULL, Color32::WHITE);
        }
        if response.clicked() {
            self.toggle_play();
        }
    }

    fn controls(&mut self, ui: &mut Ui) -> Edit {
        let mut edit = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let label = if self.playing { "Pause" } else { "Play" };
            let play = egui::Button::new(label).min_size(vec2(56.0, 0.0));
            if ui.add(play).clicked() {
                self.toggle_play();
            }
            for (i, speed) in SPEEDS.iter().enumerate() {
                if ui
                    .selectable_label(self.speed == i, format!("{speed}×"))
                    .clicked()
                {
                    self.set_speed(i);
                }
            }
            ui.separator();
            if ui.button("Start (S)").clicked() {
                self.sessions.start(self.position);
                edit = Some(Ok(()));
            }
            if ui.button("End (E)").clicked() {
                edit = Some(self.sessions.end(self.position));
            }
            if ui.button("Split (X)").clicked() {
                edit = Some(self.sessions.split(self.position));
            }
            let undo = ui.add_enabled(self.sessions.can_undo(), egui::Button::new("Undo"));
            if undo.clicked() {
                self.sessions.undo();
                edit = Some(Ok(()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.monospace(format!(
                    "{} / {}",
                    format_time(self.position),
                    format_time(self.duration)
                ));
            });
        });
        self.timeline(ui);
        ui.label(RichText::new(HELP).small());
        ui.add_space(2.0);
        edit
    }

    fn timeline(&mut self, ui: &mut Ui) {
        let size = vec2(ui.available_width(), 86.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let strip = rect.with_max_y(rect.top() + 56.0);
        let marks = Rect::from_min_max(pos2(rect.left(), strip.bottom() + 4.0), rect.max);
        let x_at = |t: f64| rect.left() + (t / self.duration) as f32 * rect.width();
        let painter = ui.painter_at(rect);

        // Show as many thumbnails as fit, picked evenly.
        painter.rect_filled(strip, 0.0, Color32::from_gray(20));
        let ideal = strip.height() * 16.0 / 9.0;
        let shown = ((strip.width() / ideal).round() as usize).clamp(1, THUMBS);
        let width = strip.width() / shown as f32;
        for slot in 0..shown {
            let index = (slot * 2 + 1) * THUMBS / (shown * 2);
            if let Some(thumb) = &self.thumbs[index] {
                let min = pos2(strip.left() + slot as f32 * width, strip.top());
                let cell = Rect::from_min_size(min, vec2(width, strip.height()));
                painter.image(thumb.id(), cell, FULL, Color32::WHITE);
            }
        }

        painter.rect_filled(marks, 0.0, Color32::from_gray(35));
        for (i, session) in self.sessions.list().iter().enumerate() {
            let color = session.end().map_or(OPEN_SESSION, |_| SESSION);
            for part in session.parts() {
                let ends = x_at(part.start)..=x_at(part.end_or(self.duration));
                let bar = Rect::from_x_y_ranges(ends, marks.y_range());
                painter.rect_filled(bar.shrink2(vec2(0.5, 0.0)), 3.0, color);
                for x in [bar.left(), bar.right()] {
                    painter.vline(x, strip.y_range(), Stroke::new(1.5, color));
                }
                painter.with_clip_rect(bar).text(
                    bar.center(),
                    Align2::CENTER_CENTER,
                    i + 1,
                    FontId::proportional(14.0),
                    Color32::BLACK,
                );
            }
            // A line through the gap shows that the parts belong together.
            for pair in session.parts().windows(2) {
                let gap = x_at(pair[0].end_or(self.duration))..=x_at(pair[1].start);
                painter.hline(gap, marks.center().y, Stroke::new(3.0, color));
            }
        }
        for offset in self.reel.offsets().skip(1) {
            painter.vline(x_at(offset), rect.y_range(), Stroke::new(3.0, BOUNDARY));
        }

        painter.vline(
            x_at(self.position),
            rect.y_range(),
            Stroke::new(2.0, PLAYHEAD),
        );

        let time_at =
            |x: f32| f64::from(((x - rect.left()) / rect.width()).clamp(0.0, 1.0)) * self.duration;
        if let Some(pointer) = response.hover_pos() {
            painter.vline(
                pointer.x,
                rect.y_range(),
                Stroke::new(1.0, Color32::from_white_alpha(120)),
            );
            let left = pointer.x < rect.center().x;
            let anchor = if left {
                Align2::LEFT_TOP
            } else {
                Align2::RIGHT_TOP
            };
            let offset = if left { 5.0 } else { -5.0 };
            let galley = painter.layout_no_wrap(
                format_time(time_at(pointer.x)),
                FontId::monospace(13.0),
                Color32::WHITE,
            );
            let at = pos2(pointer.x + offset, strip.top() + 3.0);
            let text = anchor.anchor_size(at, galley.size());
            painter.rect_filled(text.expand(2.0), 2.0, Color32::from_black_alpha(190));
            painter.galley(text.min, galley, Color32::WHITE);
        }
        let moved = response.clicked() || response.drag_started() || response.dragged();
        if moved && let Some(pointer) = response.interact_pointer_pos() {
            let t = time_at(pointer.x);
            if t != self.position {
                self.seek(t);
            }
        }
    }

    /// Lists the videos in timeline order. They can only move while nothing is
    /// marked, because marks are positions on the whole timeline.
    fn video_list(&mut self, ui: &mut Ui) {
        let can_edit = self.sessions.list().is_empty() && self.export.is_none();
        let mut reel = None;
        ui.heading("Videos");
        egui::ScrollArea::vertical()
            .id_salt("videos")
            .max_height(130.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (index, source) in self.reel.sources.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let up = egui::Button::new("Up").small();
                        if ui.add_enabled(can_edit && index > 0, up).clicked() {
                            let mut next = self.reel.clone();
                            next.sources.swap(index, index - 1);
                            reel = Some(next);
                        }
                        let remove = egui::Button::new("Remove").small();
                        if ui.add_enabled(can_edit, remove).clicked() {
                            let mut next = self.reel.clone();
                            next.sources.remove(index);
                            reel = Some(next);
                        }
                        ui.add(egui::Label::new(source.name()).truncate());
                    });
                }
            });
        if let Some(reel) = reel {
            // Undoing would bring back marks that now point at other videos.
            self.sessions = Sessions::default();
            self.set_reel(ui.ctx(), reel);
        }
    }

    fn session_list(&mut self, ui: &mut Ui) -> Edit {
        if self.sessions.list().is_empty() {
            ui.add_space(8.0);
            ui.label("Press S where a session starts and E where it ends.");
            ui.add_space(4.0);
            ui.label("Or press X between two sessions to split there and keep everything.");
        }
        let mut edit = None;
        for index in 0..self.sessions.list().len() {
            let session = &self.sessions.list()[index];
            let (start, end) = (session.start(), session.end());
            let parts = session.parts().len();
            let is_last = index + 1 == self.sessions.list().len();
            let length: f64 = session
                .parts()
                .iter()
                .map(|p| p.end_or(self.duration) - p.start)
                .sum();
            ui.push_id(index, |ui| {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.strong(format!("{}", index + 1));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Delete").clicked() {
                                edit = Some((index, Change::Delete));
                            }
                            ui.add(
                                egui::TextEdit::singleline(self.sessions.name_mut(index))
                                    .hint_text("Name (optional)")
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    });
                    ui.horizontal(|ui| {
                        if ui
                            .link(format_time(start))
                            .on_hover_text("Go to start")
                            .clicked()
                        {
                            self.seek(start);
                        }
                        ui.label("to");
                        match end {
                            Some(end) => {
                                let link = ui.link(format_time(end)).on_hover_text("Go to end");
                                if link.clicked() {
                                    self.seek(end);
                                }
                            }
                            None => {
                                ui.colored_label(OPEN_SESSION, "the end");
                            }
                        }
                        ui.weak(match parts {
                            1 => format!("({})", format_time(length)),
                            _ => format!("({} in {parts} parts)", format_time(length)),
                        });
                    });
                    ui.horizontal(|ui| {
                        if ui.small_button("Start here").clicked() {
                            edit = Some((index, Change::Start));
                        }
                        if ui.small_button("End here").clicked() {
                            edit = Some((index, Change::End));
                        }
                        let join = egui::Button::new("Join next").small();
                        if ui
                            .add_enabled(!is_last, join)
                            .on_hover_text("Make one file from this session and the next")
                            .clicked()
                        {
                            edit = Some((index, Change::Join));
                        }
                    });
                });
            });
        }
        edit.map(|(index, change)| match change {
            Change::Start => self.sessions.set_start(index, self.position),
            Change::End => self.sessions.set_end(index, self.position),
            Change::Join => self.sessions.join_next(index),
            Change::Delete => {
                self.sessions.remove(index);
                Ok(())
            }
        })
    }

    fn start_export(&mut self, ctx: &egui::Context, send_to: Option<String>) -> anyhow::Result<()> {
        if self.playing {
            self.toggle_play();
        }
        let sessions = self.sessions.list().iter().map(|session| {
            let parts = session.parts().iter();
            let segments = parts
                .flat_map(|p| self.reel.segments(p.start, p.end_or(self.duration)))
                .collect();
            Request {
                segments,
                file: session.file.clone(),
                name: session.name.clone(),
            }
        });
        let clips = media::clips(&self.folder, sessions.collect(), self.quality)?;
        let ctx = ctx.clone();
        let repaint = move || ctx.request_repaint();
        self.export = Some(Export::start(self.output_folder(), clips, send_to, repaint));
        Ok(())
    }

    fn send_again(&mut self, ctx: &egui::Context, address: String) {
        let ctx = ctx.clone();
        let repaint = move || ctx.request_repaint();
        let files = std::mem::take(&mut self.unsent);
        self.export = Some(Export::send(self.output_folder(), files, address, repaint));
    }

    fn finish_export(&mut self, upload: &Upload) -> Option<Message> {
        let state = self.export.as_ref()?.state();
        let result = state.result?;
        let export = self.export.take()?;
        // Keep the ones of earlier exports that still have to be sent.
        self.unsent.extend(state.unsent);
        let link = (state.sent > 0).then(|| rallylog::complete(&upload.address));
        Some(match result {
            Ok(()) if state.sent > 0 => Message {
                text: format!("rallylog is analysing {}", sessions(state.sent)),
                error: false,
                link,
            },
            Ok(()) => Message {
                text: format!("Saved {} to {}", export.total, export.folder.display()),
                error: false,
                link,
            },
            Err(text) => Message {
                link,
                ..error(text)
            },
        })
    }
}

fn sessions(count: usize) -> String {
    match count {
        1 => "1 session".to_owned(),
        _ => format!("{count} sessions"),
    }
}

enum Change {
    Start,
    End,
    Join,
    Delete,
}

fn error(text: impl Into<String>) -> Message {
    Message {
        text: text.into(),
        error: true,
        link: None,
    }
}

fn start_decoding(ctx: &egui::Context, reel: &Reel) -> (Player, Receiver<(usize, Vec<u8>)>) {
    let repaint = || {
        let ctx = ctx.clone();
        move || ctx.request_repaint()
    };
    (
        Player::new(reel.clone(), repaint()),
        media::thumbnails(reel.clone(), THUMBS, repaint()),
    )
}

fn show_folder(folder: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(folder).spawn();
}
