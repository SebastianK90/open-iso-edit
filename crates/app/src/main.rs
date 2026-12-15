#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod i18n;
mod theme;

fn main() -> eframe::Result {
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("open-iso-edit")
            .with_app_id("open-iso-edit")
            .with_inner_size([1320.0, 820.0])
            .with_min_inner_size([900.0, 560.0])
            .with_icon(theme::icon()),
        ..Default::default()
    };
    eframe::run_native(
        "open-iso-edit",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, open)))),
    )
}
