use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, FontId, Key, KeyboardShortcut, Layout, Modifiers,
    Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2,
};

use crate::media::{self, Export, Player};
use crate::sessions::{Sessions, format_time};

const SPEEDS: [f64; 5] = [1.0, 2.0, 4.0, 8.0, 16.0];
const THUMBS: usize = 48;
const VIDEO_EXTENSIONS: [&str; 8] = ["mp4", "mov", "mkv", "avi", "m4v", "mts", "m2ts", "webm"];
const SESSION: Color32 = Color32::from_rgb(76, 194, 128);
const OPEN_SESSION: Color32 = Color32::from_rgb(240, 180, 60);
const PLAYHEAD: Color32 = Color32::from_rgb(255, 80, 80);
const FULL: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

const HELP: &str = "Space: play or pause    Left/Right: 5 s, with Shift 1 s, with Ctrl 1 min    \
                    Up/Down: speed    S: start    E: end    X: split    Ctrl+Z: undo";

pub struct App {
    video: Option<Video>,
    /// A video whose length is being read.
    opening: Option<Receiver<Result<Video, String>>>,
    dialog: Option<Receiver<Picked>>,
    message: Option<Message>,
}

enum Picked {
    Video(PathBuf),
    Folder(PathBuf),
    Nothing,
}

struct Message {
    text: String,
    error: bool,
}

struct Video {
    path: PathBuf,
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
    export: Option<Export>,
}

impl App {
    pub fn new(ctx: &egui::Context, video: Option<PathBuf>) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        let mut app = Self {
            video: None,
            opening: None,
            dialog: None,
            message: None,
        };
        if let Some(path) = video {
            app.open(ctx, path);
        }
        app
    }

    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.exporting() {
            self.message = Some(error("Wait for the export to finish first"));
            return;
        }
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let video = Video::open(&ctx, path).map_err(|e| format!("{e:#}"));
            let _ = sender.send(video);
            ctx.request_repaint();
        });
        self.opening = Some(receiver);
        self.message = None;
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

    fn pick_video(&mut self, ctx: &egui::Context) {
        self.pick(ctx, || {
            rfd::FileDialog::new()
                .add_filter("Videos", &VIDEO_EXTENSIONS)
                .add_filter("All files", &["*"])
                .pick_file()
                .map_or(Picked::Nothing, Picked::Video)
        });
    }

    fn exporting(&self) -> bool {
        self.video.as_ref().is_some_and(|v| v.export.is_some())
    }

    fn receive(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.opening.as_ref().and_then(|r| r.try_recv().ok()) {
            self.opening = None;
            match result {
                Ok(video) => self.video = Some(video),
                Err(text) => self.message = Some(error(text)),
            }
        }
        if let Some(picked) = self.dialog.as_ref().and_then(|r| r.try_recv().ok()) {
            self.dialog = None;
            match picked {
                Picked::Video(path) => self.open(ctx, path),
                Picked::Folder(folder) => {
                    if let Some(video) = &mut self.video {
                        video.folder = folder;
                    }
                }
                Picked::Nothing => {}
            }
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_owned()));
        if let Some(path) = dropped {
            self.open(ctx, path);
        }
        if let Some(video) = &mut self.video {
            video.receive(ctx);
            if let Some(message) = video.finish_export() {
                self.message = Some(message);
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let open = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
        if ctx.input_mut(|i| i.consume_shortcut(&open)) {
            self.pick_video(ctx);
        }
        if ctx.text_edit_focused() {
            return;
        }
        if let Some(video) = &mut self.video
            && let Some(result) = video.shortcuts(ctx)
        {
            self.message = result.err().map(error);
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open video…").clicked() {
                self.pick_video(ui.ctx());
            }
            if let Some(video) = &self.video {
                ui.strong(file_name(&video.path));
            }
            if self.opening.is_some() {
                ui.spinner();
            }
            if let Some(message) = &self.message {
                let color = if message.error { PLAYHEAD } else { SESSION };
                ui.colored_label(color, &message.text);
            }
        });
    }

    fn side_panel(&mut self, ui: &mut Ui) {
        let Some(video) = &mut self.video else { return };
        ui.add_space(6.0);
        ui.heading("Sessions");
        let footer = 118.0;
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - footer)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(result) = video.session_list(ui) {
                    self.message = result.err().map(error);
                }
            });
        ui.separator();
        let change = ui
            .horizontal(|ui| {
                ui.label("Save to");
                if ui.button("Show").clicked() {
                    show_folder(&video.folder);
                }
                ui.add_enabled(video.export.is_none(), egui::Button::new("Change…"))
                    .clicked()
            })
            .inner;
        if change {
            let start = video.folder.clone();
            self.pick(ui.ctx(), move || {
                rfd::FileDialog::new()
                    .set_directory(start)
                    .pick_folder()
                    .map_or(Picked::Nothing, Picked::Folder)
            });
        }
        let Some(video) = &mut self.video else { return };
        ui.add(egui::Label::new(video.folder.to_string_lossy()).truncate());
        ui.add_space(4.0);
        if let Some(export) = &video.export {
            let done = export.state().done;
            ui.add(
                egui::ProgressBar::new((done / export.total as f64) as f32).text(format!(
                    "{} of {}",
                    (done as usize + 1).min(export.total),
                    export.total
                )),
            );
            if ui.button("Cancel").clicked() {
                export.cancel();
            }
        } else {
            let count = video.sessions.list().len();
            let label = match count {
                1 => "Export 1 session".to_owned(),
                _ => format!("Export {count} sessions"),
            };
            let button = egui::Button::new(RichText::new(label).size(16.0))
                .min_size(vec2(ui.available_width(), 36.0));
            if ui.add_enabled(count > 0, button).clicked() {
                self.message = None;
                video.start_export(ui.ctx());
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.shortcuts(&ctx);

        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        if self.video.is_some() {
            egui::Panel::right("sessions")
                .resizable(false)
                .exact_size(300.0)
                .show(ui, |ui| self.side_panel(ui));
            egui::Panel::bottom("timeline").show(ui, |ui| {
                if let Some(video) = &mut self.video
                    && let Some(result) = video.controls(ui)
                {
                    self.message = result.err().map(error);
                }
            });
        }
        egui::CentralPanel::default().show(ui, |ui| match &mut self.video {
            Some(video) => video.preview(ui),
            None => {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Drop a video here, or press Ctrl+O").size(20.0));
                });
            }
        });
    }
}

/// The result of an edit, or `None` when nothing was edited.
type Edit = Option<Result<(), &'static str>>;

impl Video {
    fn open(ctx: &egui::Context, path: PathBuf) -> anyhow::Result<Self> {
        let duration = media::duration(&path)?;
        let repaint = || {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let mut player = Player::new(path.clone(), duration, repaint());
        player.still(0.0);
        Ok(Self {
            incoming_thumbs: media::thumbnails(path.clone(), duration, THUMBS, repaint()),
            folder: path.parent().unwrap_or(Path::new("")).to_owned(),
            path,
            duration,
            player,
            frame: None,
            thumbs: vec![None; THUMBS],
            position: 0.0,
            playing: false,
            speed: 0,
            sessions: Sessions::default(),
            export: None,
        })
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
            let color = session.end.map_or(OPEN_SESSION, |_| SESSION);
            let end = session.end.unwrap_or(self.duration);
            let bar = Rect::from_x_y_ranges(x_at(session.start)..=x_at(end), marks.y_range());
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
            let (start, end) = (session.start, session.end);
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
                                ui.weak(format!("({})", format_time(end - start)));
                            }
                            None => {
                                ui.colored_label(OPEN_SESSION, "end of video");
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.small_button("Start here").clicked() {
                            edit = Some((index, Change::Start));
                        }
                        if ui.small_button("End here").clicked() {
                            edit = Some((index, Change::End));
                        }
                    });
                });
            });
        }
        edit.map(|(index, change)| match change {
            Change::Start => self.sessions.set_start(index, self.position),
            Change::End => self.sessions.set_end(index, self.position),
            Change::Delete => {
                self.sessions.remove(index);
                Ok(())
            }
        })
    }

    fn start_export(&mut self, ctx: &egui::Context) {
        if self.playing {
            self.toggle_play();
        }
        let sessions: Vec<_> = self
            .sessions
            .list()
            .iter()
            .map(|s| (s.start, s.end.unwrap_or(self.duration), s.name.as_str()))
            .collect();
        let clips = media::clips(&self.path, &self.folder, &sessions);
        let ctx = ctx.clone();
        self.export = Some(Export::start(
            self.path.clone(),
            self.folder.clone(),
            clips,
            move || ctx.request_repaint(),
        ));
    }

    fn finish_export(&mut self) -> Option<Message> {
        let result = self.export.as_ref()?.state().result?;
        let export = self.export.take()?;
        Some(match result {
            Ok(()) => Message {
                text: format!("Exported {} to {}", export.total, export.folder.display()),
                error: false,
            },
            Err(text) => error(text),
        })
    }
}

enum Change {
    Start,
    End,
    Delete,
}

fn error(text: impl Into<String>) -> Message {
    Message {
        text: text.into(),
        error: true,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn show_folder(folder: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(folder).spawn();
}
