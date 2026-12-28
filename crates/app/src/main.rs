#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod i18n;
mod recent;
mod soft;
mod strings;
mod theme;

fn main() -> Result<(), winit::error::EventLoopError> {
    let open = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let viewport = egui::ViewportBuilder::default()
        .with_title("open-iso-edit")
        .with_app_id("open-iso-edit")
        .with_inner_size([924.0, 574.0])
        .with_min_inner_size([800.0, 480.0])
        // Linux: no system title bar; the app header carries the window controls.
        .with_decorations(!app::CSD)
        .with_icon(theme::icon());
    let ctx = egui::Context::default();
    let mut app = app::App::new(&ctx, open);
    soft::run(ctx, viewport, move |ui| app.ui(ui))
}
