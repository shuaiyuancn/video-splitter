// Do not open a console window next to the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod media;
mod rallies;
mod rallylog;
mod reel;
mod sessions;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        // Only settings are kept, not the size of the window.
        persist_window: false,
        ..Default::default()
    };
    // "Open with" and dropping files on the program pass them as arguments.
    let files = std::env::args_os().skip(1).map(Into::into).collect();
    eframe::run_native(
        "Video Splitter",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, files, cc.storage)))),
    )
}
