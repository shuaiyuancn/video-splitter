// Do not open a console window next to the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod media;
mod sessions;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    // "Open with" and dropping a video on the program pass it as an argument.
    let video = std::env::args_os().nth(1).map(Into::into);
    eframe::run_native(
        "Video Splitter",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, video)))),
    )
}
