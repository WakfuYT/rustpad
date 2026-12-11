#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod buffer;
mod editor;
mod search;
mod updater;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([480.0, 320.0])
            .with_title("RustPad")
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "RustPad",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
